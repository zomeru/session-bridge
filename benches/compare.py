#!/usr/bin/env python3
"""Compare release builds on isolated synthetic Claude transcripts on Linux or WSL."""

import argparse
import csv
import json
import random
import statistics
import string
import subprocess
import sys
import tempfile
import time
import uuid
from pathlib import Path

CASES = {"small": (12, 8, 32), "medium": (120, 32, 512), "large": (1200, 64, 5000)}
QUERY = "needle"
SELECTED = str(uuid.UUID(int=1))


def generate(home, workspace, count, typical, largest):
    rng = random.Random(148)
    project = home / "projects" / workspace.name
    project.mkdir(parents=True)
    bytes_written = 0
    for number in range(count):
        session = str(uuid.UUID(int=number + 1))
        path = project / f"{session}.jsonl"
        previous = None
        title = "Benchmark needle" if number == 0 else f"Benchmark {number:04}"
        with path.open("w", encoding="utf-8") as stream:
            for offset in range(largest if number == 0 else typical):
                role = "user" if offset % 2 == 0 else "assistant"
                node = str(uuid.UUID(int=(number + 1) * 10000 + offset))
                length = 1024 if number == 0 else 256
                text = "".join(rng.choices(string.ascii_letters + "    ", k=length))
                if offset == 0:
                    text = f"{title}: {text}"
                record = {
                    "type": role,
                    "uuid": node,
                    "parentUuid": previous,
                    "sessionId": session,
                    "cwd": str(workspace),
                    "version": "2.1.308",
                    "timestamp": "2026-10-11T00:00:00Z",
                    "message": {
                        "id": "msg_" + node,
                        "role": role,
                        "content": [{"type": "text", "text": text}],
                    },
                }
                stream.write(json.dumps(record, separators=(",", ":")) + "\n")
                previous = node
            record = {
                "type": "custom-title",
                "sessionId": session,
                "customTitle": title,
            }
            stream.write(json.dumps(record, separators=(",", ":")) + "\n")
        bytes_written += path.stat().st_size
    return bytes_written, project / f"{SELECTED}.jsonl"


def run(command, environment, workspace, *, measure=True):
    with tempfile.TemporaryFile() as stderr, tempfile.NamedTemporaryFile() as metrics:
        start = time.perf_counter()
        child = subprocess.run(
            ["/usr/bin/time", "-f", "%U,%S,%M", "-o", metrics.name, *command]
            if measure
            else command,
            cwd=workspace,
            check=False,
            env=environment,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL if measure else subprocess.PIPE,
            stderr=stderr,
        )
        elapsed = (time.perf_counter() - start) * 1000
        if child.returncode != 0:
            stderr.seek(0)
            diagnostic = (child.stdout or b"") + stderr.read(4096)
            raise RuntimeError(
                f"{command[:3]} exited {child.returncode}: {diagnostic[:4096].decode(errors='replace')}"
            )
        if not measure:
            result = json.loads(child.stdout)
            if not result["ok"]:
                raise RuntimeError(f"{command[:3]} reported a failed operation")
            return result["data"]
        user, system, rss = metrics.read().decode().strip().split(",")
        return elapsed, (float(user) + float(system)) * 1000, int(rss)


def sample(writer, dataset, language, name, samples, operation):
    measurements = [operation(i) for i in range(samples)]
    medians = [round(statistics.median(column), 3) for column in zip(*measurements)]
    writer.writerow([dataset, language, name, samples, *medians])
    sys.stdout.flush()


def benchmark(writer, dataset, size, binaries, *, root):
    workspace = root / "workspace"
    workspace.mkdir()
    claude = root / "claude"
    bytes_written, selected_file = generate(claude, workspace, *size)
    print(
        f"{dataset}: {size[0]} sessions, {size[2]} messages in selected session, {bytes_written} bytes",
        file=sys.stderr,
    )
    (root / "codex").mkdir()
    (root / "home").mkdir()
    environment = {
        "HOME": str(root / "home"),
        "PATH": "/usr/bin:/bin",
        "LANG": "C.UTF-8",
        "PYTHONUTF8": "1",
        "SESSIONBRIDGE_NO_UPDATE_CHECK": "1",
        "CLAUDE_CONFIG_DIR": str(claude),
        "CODEX_HOME": str(root / "codex"),
        "XDG_DATA_HOME": str(root / "xdg"),
    }

    for language, binary in binaries.items():
        benchmark_client(
            writer,
            dataset,
            size[0],
            language,
            binary,
            root,
            workspace,
            selected_file,
            environment,
        )


def benchmark_client(
    writer,
    dataset,
    expected_count,
    language,
    binary,
    root,
    workspace,
    selected_file,
    environment,
):
    python = language == "python"
    state = root / language
    state.mkdir()
    source = ("claude-local:" if python else "claude:") + SELECTED
    target = "codex-local" if python else "codex"
    listing = (
        ["list", "--tool", "claude", "--all-projects"]
        if python
        else ["list", "--agent", "claude"]
    )
    search = [*listing, "--search", QUERY] if python else ["search", QUERY]
    inspect = ["show" if python else "inspect", source]
    handoff = ["--to", target, "--mode", "handoff"]
    convert = ["convert", source, *handoff]

    def command(args, *, home=state / "main", measure=True):
        env = environment | {
            "SESSION_BRIDGE_HOME": str(home),
            "SESSIONBRIDGE_HOME": str(home),
        }
        return run([binary, *args], env, workspace, measure=measure)

    def data(args, home=state / "main"):
        return command([*args, "--json"], home=home, measure=False)

    def sessions(response):
        return response if python else response["sessions"]

    def measure(name, args, samples=5, *, fresh_state=False):
        def operation(i):
            argv = args(i) if callable(args) else args
            return command(
                argv, home=state / f"{name}-{i}" if fresh_state else state / "main"
            )

        sample(writer, dataset, language, name, samples, operation)

    measure("first --version", ["--version"], 1)
    measure("warm --version", ["--version"], 9)
    measure("warm --help", ["--help"], 7)
    if len(sessions(data(listing))) != expected_count:
        raise RuntimeError(f"{language} did not discover all synthetic sessions")
    measure("list", [*listing, "--json"])
    if len(sessions(data(search, state / "validate-search"))) != 1:
        raise RuntimeError(
            f"{language} metadata search did not select the benchmark session"
        )
    if not python:
        measure("initial index", ["index", "--json"], fresh_state=True)
        measure("metadata search, empty index", [*search, "--json"], fresh_state=True)
        data(["index"])

        def incremental(i):
            with selected_file.open("a", encoding="utf-8") as stream:
                stream.write(
                    json.dumps({"type": "benchmark-noise", "sequence": i}) + "\n"
                )
            return ["index", "--json"]

        original_size = selected_file.stat().st_size
        try:
            measure("index refresh, one changed session", incremental)
        finally:
            with selected_file.open("r+b") as stream:
                stream.truncate(original_size)
        data(["index"])
    measure("metadata search", [*search, "--json"])
    measure("inspect", [*inspect, "--json"])
    measure("handoff preview", [*convert, "--dry-run", "--json"])
    measure("handoff write", [*convert, "--json"], 3, fresh_state=True)

    def export(i):
        path = str(state / f"{i}.sbridge")
        return ["export", source, *(["--output", path] if python else [path]), "--json"]

    measure("archive export", export, 3)
    import_args = ["import", str(state / "0.sbridge"), *handoff]
    measure("archive import preview", [*import_args, "--dry-run", "--json"], 3)
    measure("archive import write", [*import_args, "--json"], 3, fresh_state=True)
    if not python:
        measure(
            "sync initial checkpoint",
            ["sync", "link", source, "--name", "bench", "--json"],
            3,
            fresh_state=True,
        )
        data(["sync", "link", source, "--name", "bench"])
        measure(
            "sync unchanged session", ["sync", "check", "bench", source, "--json"], 3
        )
    launcher_size = Path(binary).stat().st_size
    print(
        f"{language} executable or script size: {launcher_size} bytes", file=sys.stderr
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--rust", type=Path, required=True, help="Release session-bridge executable"
    )
    parser.add_argument(
        "--python", type=Path, required=True, help="Reference sessionbridge entry point"
    )
    parser.add_argument(
        "--case",
        choices=CASES,
        action="append",
        help="Dataset, repeatable. Default: all",
    )
    args = parser.parse_args()
    if not sys.platform.startswith("linux"):
        parser.error("this benchmark requires GNU time on Linux or WSL")
    binaries = {
        "rust": str(args.rust.resolve(strict=True)),
        "python": str(args.python.resolve(strict=True)),
    }
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(
        [
            "dataset",
            "implementation",
            "workload",
            "samples",
            "wall_ms",
            "cpu_ms",
            "peak_rss_kib",
        ]
    )
    with tempfile.TemporaryDirectory(prefix="session-bridge-benchmark-") as temporary:
        for name in dict.fromkeys(args.case or CASES):
            directory = Path(temporary) / name
            directory.mkdir()
            benchmark(writer, name, CASES[name], binaries, root=directory)


if __name__ == "__main__":
    main()
