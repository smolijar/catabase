# Exercise install.ps1 with disposable downloads and a simulated setup process.
$ErrorActionPreference = 'Stop'
$env:OS = 'Windows_NT'
$env:PROCESSOR_ARCHITEW6432 = 'AMD64'
$env:PROCESSOR_ARCHITECTURE = 'x86'
$installerScript = Join-Path $PSScriptRoot '../../install.ps1'
$bootstrap = [scriptblock]::Create((Get-Content -Raw -LiteralPath $installerScript))
$releaseBase = 'https://github.com/smolijar/catabase/releases'
$assetName = 'Catabase-windows-x64-setup.exe'
$testState = @{}

function Get-Process { }

function curl.exe {
    $url = $args[-1]
    $testState.Requests += $url
    $global:LASTEXITCODE = 0
    if ($url -eq "$releaseBase/latest") {
        return "$releaseBase/tag/v0.1.11"
    }

    $output = $args[[array]::IndexOf($args, '--output') + 1]
    $testState.Stage = Split-Path -Parent $output
    switch ($url) {
        "$releaseBase/download/v0.1.11/$assetName" {
            [IO.File]::WriteAllText($output, 'disposable installer fixture')
        }
        "$releaseBase/download/v0.1.11/SHA256SUMS" {
            $digest = (Get-FileHash -LiteralPath (Join-Path $testState.Stage $assetName)).Hash.ToLowerInvariant()
            if ($testState.BadChecksum) { $digest = '0' * 64 }
            [IO.File]::WriteAllText($output, "$digest  ./$assetName`n")
        }
        default { throw "Unexpected download URL $url" }
    }
}

function Start-Process {
    param([string] $FilePath, [switch] $Wait, [switch] $PassThru)
    if ($FilePath -ne (Join-Path $testState.Stage $assetName) -or -not $Wait -or -not $PassThru) {
        throw 'Setup process invoked incorrectly.'
    }
    $testState.Started = $true
    return @{ ExitCode = $testState.SetupExit }
}

foreach ($testCase in @(
    @{ BadChecksum = $false; SetupExit = 0; ExpectedError = ''; Started = $true },
    @{ BadChecksum = $true; SetupExit = 0; ExpectedError = 'checksum mismatch'; Started = $false },
    @{ BadChecksum = $false; SetupExit = 2; ExpectedError = 'setup exited with code 2'; Started = $true }
)) {
    $testState = $testCase.Clone()
    $testState.Requests = @()
    $testState.Started = $false
    $errorText = ''
    try { & $bootstrap } catch { $errorText = $_.Exception.Message }

    if (($testCase.ExpectedError -and $errorText -notlike "*$($testCase.ExpectedError)*") -or
        (-not $testCase.ExpectedError -and $errorText)) {
        throw "Unexpected installer result '$errorText', expected '$($testCase.ExpectedError)'."
    }
    if ($testState.Started -ne $testCase.Started) { throw 'Unexpected setup launch.' }
    $expectedUrls = @("$releaseBase/latest", "$releaseBase/download/v0.1.11/$assetName", "$releaseBase/download/v0.1.11/SHA256SUMS")
    if (($testState.Requests -join ',') -cne ($expectedUrls -join ',')) { throw 'Unexpected release requests.' }
    if (Test-Path -LiteralPath $testState.Stage) { throw 'Installer files were left behind.' }
}
