param(
    [Parameter(Mandatory = $true)][string]$StagingPath,
    [switch]$RequireSignature
)
$ErrorActionPreference = "Stop"
$installer = @(Get-ChildItem -LiteralPath $StagingPath -Filter "*-setup.exe" -File)
if ($installer.Count -ne 1) { throw "Expected one NSIS installer in $StagingPath." }
if ($RequireSignature -and (Get-AuthenticodeSignature -LiteralPath $installer[0].FullName).Status -ne "Valid") {
    throw "Installer Authenticode signature did not validate."
}
$install = Join-Path ([System.IO.Path]::GetTempPath()) ("agentmail-smoke-" + [guid]::NewGuid())
$app = $null
try {
    # NSIS requires the directory argument last and unquoted, even with spaces.
    $result = Start-Process -FilePath $installer[0].FullName -ArgumentList ("/S /D=" + $install) -Wait -PassThru
    if ($result.ExitCode -ne 0) { throw "NSIS exited with code $($result.ExitCode)." }
    $exe = Join-Path $install "agentmail-app.exe"
    if (!(Test-Path -LiteralPath $exe -PathType Leaf)) { throw "AgentMail executable missing after installation." }
    if ($RequireSignature -and (Get-AuthenticodeSignature -LiteralPath $exe).Status -ne "Valid") {
        throw "Installed executable Authenticode signature did not validate."
    }
    $app = Start-Process -FilePath $exe -PassThru
    $until = (Get-Date).AddSeconds(30)
    do {
        Start-Sleep -Milliseconds 250
        $app.Refresh()
        if ($app.HasExited) { throw "Installed app exited before opening a window." }
    } until ($app.MainWindowHandle -ne 0 -or (Get-Date) -gt $until)
    if ($app.MainWindowHandle -eq 0) { throw "Installed app did not open a window within 30 seconds." }
    Write-Output "NSIS install and launch verified. Version: $((Get-Item -LiteralPath $exe).VersionInfo.ProductVersion)"
}
finally {
    if ($null -ne $app -and !$app.HasExited) {
        if (!$app.CloseMainWindow() -or !$app.WaitForExit(5000)) { Stop-Process -Id $app.Id -Force }
    }
    $uninstaller = Join-Path $install "uninstall.exe"
    if (Test-Path -LiteralPath $uninstaller) {
        $removed = Start-Process -FilePath $uninstaller -ArgumentList "/S" -Wait -PassThru
        if ($removed.ExitCode -ne 0) { throw "NSIS uninstall exited with code $($removed.ExitCode)." }
    }
    if (Test-Path -LiteralPath $install) { Remove-Item -LiteralPath $install -Recurse -Force }
}
