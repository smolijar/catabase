$ErrorActionPreference = 'Stop'
$installer = (Resolve-Path 'artifacts/Catabase-windows-x64-setup.exe').Path
$installDir = Join-Path $env:RUNNER_TEMP 'CatabaseSmoke'
$setup = Start-Process -FilePath $installer -ArgumentList "/S /D=$installDir" -Wait -PassThru
if ($setup.ExitCode -ne 0) { throw "Installer exited with code $($setup.ExitCode)" }

$app = Start-Process -FilePath (Join-Path $installDir 'catabase.exe') -PassThru
try {
    $deadline = (Get-Date).AddSeconds(60)
    while ((Get-Date) -lt $deadline) {
        $app.Refresh()
        if ($app.HasExited) { throw "Catabase exited with code $($app.ExitCode) before opening a window" }
        if ($app.MainWindowHandle -ne 0 -and $app.MainWindowTitle -eq 'catabase') { return }
        Start-Sleep -Milliseconds 500
    }
    throw 'The installed app did not open its window within 60 seconds'
} finally {
    if (-not $app.HasExited) { Stop-Process -Id $app.Id -Force }
}
