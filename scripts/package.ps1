# Build the single executable used by setup and the GitHub updater.
# -Apk names a finished BUA-Dive.apk, with BUA-Dive.version next to it, for the installer to carry.
# This script can't make one: scripts/package-android.sh does, on the computer that has the signing key.
# The build number counts the commits, unless BUADIVE_BUILD is set.
param([string]$Apk = $env:BUADIVE_APK)
$ErrorActionPreference = 'Stop'
$oldApk = $env:BUADIVE_APK
if ($Apk) { $Apk = (Resolve-Path -LiteralPath $Apk).Path }
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    if (!$Apk -and (Test-Path -LiteralPath 'android\dist\BUA-Dive.apk')) { $Apk = Join-Path $PWD 'android\dist\BUA-Dive.apk' }
    if ($Apk) {
        $about = [IO.Path]::ChangeExtension($Apk, 'version')
        if (!(Test-Path -LiteralPath $about)) { throw "Missing $about, which package-android.sh writes next to the app" }
        Write-Output "Carrying the Android app $((Get-Content -LiteralPath $about -Raw).Trim()) from $Apk"
    } else {
        Write-Warning 'No Android app: phones will not be offered one by this installer. Make it with scripts/package-android.sh on the computer that has its signing key, then pass it with -Apk.'
    }
    $env:BUADIVE_APK = $Apk
    cargo rustc --locked --release -p buadive-app --bin buadive -j 2 -- -C target-feature=+crt-static
    if ($LASTEXITCODE -ne 0) { throw 'Release build failed' }
    $app = Join-Path $PWD 'target\release\buadive.exe'
    $setup = Join-Path $PWD 'target\release\BUA-Dive-Setup.exe'
    Copy-Item -LiteralPath $app -Destination $setup -Force
    & $setup --version
    if ($LASTEXITCODE -ne 0) { throw 'Installer version check failed' }
    $version = (Get-Item -LiteralPath $setup).VersionInfo.FileVersion
    if ($version -notmatch '^\d+\.\d+\.\d+\.\d+$') { throw "The installer has no version and build number: $version" }
    Write-Output "Version and build $version"
    Get-FileHash -LiteralPath $setup -Algorithm SHA256
} finally {
    $env:BUADIVE_APK = $oldApk
    Pop-Location
}
