# Install the latest Catabase release on Windows x64.
$ErrorActionPreference = 'Stop'

if ($env:OS -ne 'Windows_NT') {
    throw 'This installer runs on Windows. Use install.sh on macOS and Linux.'
}
$architecture = $env:PROCESSOR_ARCHITEW6432
if (-not $architecture) { $architecture = $env:PROCESSOR_ARCHITECTURE }
if ($architecture -ne 'AMD64') { throw 'The Windows release requires x64.' }
if (-not (Get-Command curl.exe -ErrorAction SilentlyContinue)) {
    throw 'curl.exe is required. You can also download the installer from https://github.com/smolijar/catabase/releases.'
}

function Assert-CatabaseClosed {
    if (Get-Process -Name catabase -ErrorAction SilentlyContinue) {
        throw 'Quit Catabase before installing.'
    }
}

Assert-CatabaseClosed
$releaseBase = 'https://github.com/smolijar/catabase/releases'
$curlOptions = @('--disable', '--fail', '--silent', '--show-error', '--location',
    '--proto', '=https', '--proto-redir', '=https', '--connect-timeout', '15', '--retry', '2')

Write-Host 'Finding the latest Catabase release...'
$releaseUrl = curl.exe @curlOptions --head --max-time 60 --output NUL --write-out '%{url_effective}' "$releaseBase/latest"
if ($LASTEXITCODE -ne 0) { throw "No downloadable release was found. See $releaseBase." }
$release = [regex]::Match($releaseUrl, ('\A' + [regex]::Escape($releaseBase) + '/tag/(v[0-9]+\.[0-9]+\.[0-9]+)\z'))
if (-not $release.Success) { throw 'Unexpected release URL or version.' }
$tag = $release.Groups[1].Value

$stage = Join-Path ([IO.Path]::GetTempPath()) "CatabaseInstall-$([guid]::NewGuid().ToString('N'))"
New-Item -ItemType Directory -Path $stage | Out-Null
try {
    $asset = 'Catabase-windows-x64-setup.exe'
    $installer = Join-Path $stage $asset
    $manifest = Join-Path $stage 'SHA256SUMS'
    Write-Host "Downloading Catabase $tag..."
    foreach ($path in @($installer, $manifest)) {
        $name = [IO.Path]::GetFileName($path)
        curl.exe @curlOptions --max-time 600 --output $path "$releaseBase/download/$tag/$name"
        if ($LASTEXITCODE -ne 0) { throw "Could not download $name." }
    }

    $pattern = '\A(\S+)[ \t]+\*?(?:\./)?' + [regex]::Escape($asset) + '[ \t]*\z'
    $checksums = @(Select-String -LiteralPath $manifest -Pattern $pattern -CaseSensitive)
    if ($checksums.Count -ne 1 -or $checksums[0].Matches[0].Groups[1].Value -notmatch '\A[0-9a-f]{64}\z') {
        throw 'The release checksum for the installer is missing or invalid.'
    }
    $expected = $checksums[0].Matches[0].Groups[1].Value
    if ((Get-FileHash -LiteralPath $installer -Algorithm SHA256).Hash -ne $expected) {
        throw 'Download checksum mismatch. Nothing was installed.'
    }

    Assert-CatabaseClosed
    $setup = Start-Process -FilePath $installer -Wait -PassThru
    if ($setup.ExitCode -ne 0) { throw "Catabase setup exited with code $($setup.ExitCode)." }
    Write-Host "Installed Catabase $($tag.Substring(1))."
} finally {
    Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
}
