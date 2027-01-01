# Run in a dedicated PowerShell process. Only stop the installer and child from this test.
# -Apk names the Android app the installer was built with, if any.
# Tailscale can't be faked here: the last step takes away what a real Dive shares through it. Dive shares
# itself again within a minute, or when it next starts.
param([Parameter(Mandatory)][string]$Setup, [string]$Apk)
$ErrorActionPreference = 'Stop'
$source = (Resolve-Path -LiteralPath $Setup).Path
$root = Join-Path ([IO.Path]::GetTempPath()) ("dive-setup-" + [Guid]::NewGuid())
$oldPath = $env:PATH
$oldHome = $env:USERPROFILE
$oldLocal = $env:LOCALAPPDATA
$oldRoaming = $env:APPDATA
# The registry is the real user's, so what a real installation wrote there is put back at the end.
$entry = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\BUA Dive'
$run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$kept = 'Software\' + (Split-Path $root -Leaf)
$oldRun = (Get-ItemProperty -LiteralPath $run -ErrorAction SilentlyContinue).'BUA Dive'
$hadEntry = Test-Path -LiteralPath "HKCU:\$entry"
if ($hadEntry) {
    reg.exe copy "HKCU\$entry" "HKCU\$kept" /s /f | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Could not keep the entry of the real installation' }
}
if ($Apk) { $Apk = (Resolve-Path -LiteralPath $Apk).Path }
try {
    $env:LOCALAPPDATA = Join-Path $root 'Local'
    $env:APPDATA = Join-Path $root 'Roaming'
    [void][IO.Directory]::CreateDirectory($env:LOCALAPPDATA)
    [void][IO.Directory]::CreateDirectory($env:APPDATA)
    # Do not start subscription CLIs or their background tool servers in this fixture.
    $env:PATH = "$env:SystemRoot\System32;$env:SystemRoot"
    $env:USERPROFILE = $root
    $target = Join-Path $env:LOCALAPPDATA 'Programs\BUA Dive\buadive.exe'
    $shortcut = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\BUA Dive.lnk'
    $expected = (Get-FileHash -LiteralPath $source).Hash
    if (![Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($source)).Contains('level="asInvoker"')) { throw 'Windows would ask for an administrator' }
    $version = (Get-Item -LiteralPath $source).VersionInfo.FileVersion
    $android = Join-Path (Split-Path $target) 'BUA-Dive.apk'
    function Confirm-Android {
        if ($Apk) {
            if ((Get-FileHash -LiteralPath $android).Hash -ne (Get-FileHash -LiteralPath $Apk).Hash) { throw 'Android app differs' }
            if (!(Test-Path -LiteralPath ([IO.Path]::ChangeExtension($android, 'version')))) { throw 'Android version missing' }
        } elseif (Test-Path -LiteralPath $android) { throw 'An Android app this installer does not carry' }
    }

    foreach ($scenario in 'Install', 'Replace') {
        if ($scenario -eq 'Replace') {
            Set-Content -LiteralPath $android -Value 'left by an older version'
            Set-ItemProperty -LiteralPath "HKCU:\$entry" -Name DisplayVersion -Value '0.0.0.0'
        }
        # A private console exercises the Explorer launch path missed by --version.
        $installer = Start-Process -FilePath $source -WindowStyle Hidden -PassThru
        try {
            if (!$installer.WaitForExit(20000)) { throw "Setup blocked in $($installer.MainWindowTitle)" }
            if ($installer.ExitCode -ne 0) { throw "Setup exited with $($installer.ExitCode)" }
            Start-Sleep -Milliseconds 1250
            $child = Get-CimInstance Win32_Process -Filter "ParentProcessId = $($installer.Id)" |
                Where-Object { $_.ExecutablePath -eq $target }
            if (!$child) { throw 'Setup did not launch the installed application' }
            if ((Get-FileHash -LiteralPath $target).Hash -ne $expected) { throw 'Installed bytes differ' }
            if (!(Test-Path -LiteralPath $shortcut) -or
                (New-Object -ComObject WScript.Shell).CreateShortcut($shortcut).TargetPath -ne $target) {
                throw 'Incorrect Start menu shortcut'
            }
            $listed = Get-ItemProperty -LiteralPath "HKCU:\$entry"
            if ($listed.DisplayVersion -ne $version -or $listed.UninstallString -ne "`"$target`" uninstall") {
                throw "Wrong entry in the installed apps: $listed"
            }
            Confirm-Android
            Write-Output "$scenario passed. Verified installed bytes, shortcut, installed apps, Android app and running application."
        } finally {
            if (!$installer.HasExited) { $installer.Kill() }
            Get-CimInstance Win32_Process -Filter "ParentProcessId = $($installer.Id)" |
                Where-Object { $_.ExecutablePath -eq $target } |
                ForEach-Object {
                    $app = Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue
                    if ($app -and $app.Path -eq $target) { $app.Kill(); $app.WaitForExit() }
                }
        }
    }

    # The updater only swaps the program, so the new one has to do the rest when it starts.
    Set-Content -LiteralPath $android -Value 'left by an older version'
    Set-ItemProperty -LiteralPath "HKCU:\$entry" -Name DisplayVersion -Value '0.0.0.0'
    $updated = Start-Process -FilePath $target -WindowStyle Hidden -PassThru
    try {
        for ($i = 0; $i -lt 30 -and (Get-ItemProperty -LiteralPath "HKCU:\$entry").DisplayVersion -ne $version; $i++) { Start-Sleep -Seconds 1 }
        if ((Get-ItemProperty -LiteralPath "HKCU:\$entry").DisplayVersion -ne $version) { throw 'The updated application did not renew its entry' }
        if ($Apk) { Confirm-Android }
        elseif (!(Test-Path -LiteralPath $android)) { throw 'An update without the Android app removed the one that was there' }
        $refused = Start-Process -FilePath $target -ArgumentList 'uninstall', '--quiet' -WindowStyle Hidden -PassThru
        if (!$refused.WaitForExit(20000)) { $refused.Kill(); throw 'Uninstall blocked while the application runs' }
        if ($refused.ExitCode -eq 0 -or !(Test-Path -LiteralPath $target)) { throw 'Uninstall did not refuse while the application runs' }
        Write-Output 'Update passed. The new version renewed the rest, and uninstall refused while it ran.'
    } finally {
        if (!$updated.HasExited) { $updated.Kill(); $updated.WaitForExit() }
    }

    Set-ItemProperty -LiteralPath $run -Name 'BUA Dive' -Value "`"$target`" gui --background"
    $removal = Start-Process -FilePath $target -ArgumentList 'uninstall', '--quiet' -WindowStyle Hidden -PassThru
    if (!$removal.WaitForExit(60000)) { $removal.Kill(); throw 'Uninstall blocked' }
    if ($removal.ExitCode -ne 0) { throw "Uninstall exited with $($removal.ExitCode)" }
    for ($i = 0; $i -lt 30 -and (Test-Path -LiteralPath (Split-Path $target)); $i++) { Start-Sleep -Seconds 1 }
    if (Test-Path -LiteralPath (Split-Path $target)) { throw 'The installation folder is still there' }
    if (Test-Path -LiteralPath $shortcut) { throw 'The Start menu shortcut is still there' }
    if (Test-Path -LiteralPath "HKCU:\$entry") { throw 'Still listed in the installed apps' }
    if ((Get-ItemProperty -LiteralPath $run).'BUA Dive') { throw 'Still starts when signing in' }
    Write-Output 'Uninstall passed. Nothing is left except settings.'
} finally {
    if (Test-Path -LiteralPath "HKCU:\$entry") { Remove-Item -LiteralPath "HKCU:\$entry" -Recurse -Force }
    if ($hadEntry) {
        reg.exe copy "HKCU\$kept" "HKCU\$entry" /s /f | Out-Null
        if ($LASTEXITCODE -eq 0) { Remove-Item -LiteralPath "HKCU:\$kept" -Recurse -Force }
    }
    if ($oldRun) { Set-ItemProperty -LiteralPath $run -Name 'BUA Dive' -Value $oldRun }
    else { Remove-ItemProperty -LiteralPath $run -Name 'BUA Dive' -ErrorAction SilentlyContinue }
    $env:PATH = $oldPath
    $env:USERPROFILE = $oldHome
    $env:LOCALAPPDATA = $oldLocal
    $env:APPDATA = $oldRoaming
    if (Test-Path -LiteralPath $root) {
        $resolved = (Resolve-Path -LiteralPath $root).Path
        if ($resolved -eq $root -and (Split-Path $resolved -Leaf) -match '^dive-setup-[a-f0-9-]{36}$') {
            Remove-Item -LiteralPath $resolved -Recurse -Force
        }
    }
}
