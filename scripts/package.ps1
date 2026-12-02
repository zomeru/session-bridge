[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [ValidateSet('x86_64-unknown-linux-gnu', 'aarch64-unknown-linux-gnu', 'x86_64-pc-windows-msvc', 'aarch64-pc-windows-msvc', 'aarch64-apple-darwin')]
    [string] $Target,
    [string] $Binary,
    [string] $Output = 'dist'
)
$ErrorActionPreference = 'Stop'

Push-Location (Join-Path $PSScriptRoot '..')
try {
    $metadataJson = cargo metadata --locked --format-version 1 --filter-platform $Target
    if ($LASTEXITCODE -ne 0) { throw 'Could not resolve Cargo dependencies' }
    $metadata = $metadataJson | ConvertFrom-Json
    $project = @($metadata.packages | Where-Object { $_.name -eq 'zomeru-session-bridge' })
    if ($project.Count -ne 1 -or $project[0].version -cnotmatch '^[0-9]+\.[0-9]+\.[0-9]+$') {
        throw 'Expected one Cargo package with a stable semantic version'
    }
    $version = $project[0].version
    $windows = $Target.EndsWith('-windows-msvc')
    $binaryName = if ($windows) { 'session-bridge.exe' } else { 'session-bridge' }
    $extension = if ($windows) { 'zip' } else { 'tar.gz' }
    if (!$Binary) { $Binary = Join-Path $metadata.target_directory "$Target/release/$binaryName" }
    $Binary = (Resolve-Path -LiteralPath $Binary).Path
    $expectedVersion = "session-bridge $version"
    $actual = & $Binary --version
    if ($LASTEXITCODE -ne 0 -or @($actual).Count -ne 1 -or $actual -cne $expectedVersion) {
        throw "Expected an executable reporting $expectedVersion"
    }

    $Output = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Output)
    [void][IO.Directory]::CreateDirectory($Output)
    $archiveName = "session-bridge-v$version-$Target.$extension"
    $archive = Join-Path $Output $archiveName
    $checksum = "$archive.sha256"
    if ((Test-Path -LiteralPath $archive) -or (Test-Path -LiteralPath $checksum)) {
        throw "Release output already exists for $Target"
    }

    $staging = Join-Path $Output ('.package-' + [Guid]::NewGuid())
    $content = Join-Path $staging 'content'
    [void][IO.Directory]::CreateDirectory($content)
    try {
        Copy-Item -LiteralPath $Binary -Destination (Join-Path $content $binaryName)
        Copy-Item -LiteralPath @('README.md', 'LICENSE', 'LICENSE-UPSTREAM', 'CHANGELOG.md') -Destination $content
        $installer = if ($windows) { 'install.ps1' } else { 'install.sh' }
        Copy-Item -LiteralPath (Join-Path $PSScriptRoot $installer) -Destination $content
        $notices = @(
            '# Dependency license notices',
            '',
            'The notices for the locked Cargo dependencies are in the licenses directory.',
            'The pinned crate packages linked below include corresponding source.',
            '',
            '| Crate | License expression |',
            '| --- | --- |'
        )
        $licenses = Join-Path $content 'licenses'
        foreach ($dependency in ($metadata.packages | Where-Object { $_.source } | Sort-Object name, version)) {
            $crate = $dependency.name
            $revision = $dependency.version
            $sourceUrl = "https://crates.io/crates/$crate/$revision"
            $sourceDirectory = Split-Path -Parent $dependency.manifest_path
            $licenseFiles = @(Get-ChildItem -LiteralPath $sourceDirectory -File -Force | Where-Object {
                $_.Name -match '^(licen[cs]e|copying|copyright|notice|unlicense)'
            })
            if ($dependency.license_file) {
                $declaredLicense = Get-Item -LiteralPath (Join-Path $sourceDirectory $dependency.license_file)
                $licenseFiles += $declaredLicense
            }
            if (!$licenseFiles) { throw "Missing dependency license text for $crate $revision" }
            $licenseDestination = Join-Path $licenses "$crate-$revision"
            [void][IO.Directory]::CreateDirectory($licenseDestination)
            $licenseFiles | Sort-Object FullName -Unique | Copy-Item -Destination $licenseDestination
            $notices += "| [$crate $revision]($sourceUrl) | $($dependency.license) |"
        }
        Set-Content -LiteralPath (Join-Path $content 'THIRD-PARTY-NOTICES.md') -Value $notices -Encoding UTF8

        $candidate = Join-Path $staging $archiveName
        if ($windows) {
            Compress-Archive -Path (Join-Path $content '*') -DestinationPath $candidate
        } else {
            tar -czf $candidate -C $content $binaryName $installer LICENSE LICENSE-UPSTREAM README.md CHANGELOG.md THIRD-PARTY-NOTICES.md licenses
            if ($LASTEXITCODE -ne 0) { throw 'Could not build release archive' }
        }
        $hash = (Get-FileHash -LiteralPath $candidate -Algorithm SHA256).Hash.ToLowerInvariant()
        Set-Content -LiteralPath "$candidate.sha256" -Encoding ASCII -Value "$hash  $archiveName"
        Move-Item -LiteralPath $candidate -Destination $archive
        Move-Item -LiteralPath "$candidate.sha256" -Destination $checksum
        Write-Output $archive
    } finally {
        Remove-Item -LiteralPath $staging -Recurse -Force
    }
} finally {
    Pop-Location
}
