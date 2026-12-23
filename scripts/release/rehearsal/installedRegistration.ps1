param([string]$Executable, [string]$Version, [string]$Uninstaller)
$ErrorActionPreference = 'Stop'
if ($env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:RUNNER_OS -ne 'Windows' -or
    $env:EVB_RELEASE_DESKTOP -ne 'rehearsal' -or $env:EVB_RELEASE_DRY_RUN -ne 'true') {
    throw 'Expected a disposable Windows rehearsal runner'
}

# electron-builder UUID v5, keyed by the distinct com.evb.viewer.next app ID.
$id = '3cc8c0d2-7487-5a55-b3c4-c8048b406968'
$legacy = 'b68c769c-a90b-5bb3-99a0-27aba9c7c4f1'
$uninstallRoot = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall'
$install = "HKCU:\Software\$id"
$remove = "$uninstallRoot\$id"
$combine = 'HKCU:\Software\Classes\SystemFileAssociations\image\shell\EVBViewer.CombineToPdf'
$root = Split-Path -Parent $Executable

# Clean hosted account. No Electron registration before, during or after Next.
foreach ($path in @("HKCU:\Software\$legacy", "$uninstallRoot\$legacy", $combine)) {
    if (Test-Path -LiteralPath $path) { throw "Unexpected Electron registration at $path" }
}
foreach ($ext in 'pdf','djvu','djv','jp2') {
    $key = "HKCU:\Software\Classes\.$ext"
    $default = if (Test-Path -LiteralPath $key) { (Get-Item -LiteralPath $key).GetValue('') }
    foreach ($class in @($ext, ".$ext", $default) | Where-Object { $_ }) {
        $open = "HKCU:\Software\Classes\$class\shell\open\command"
        if ((Test-Path -LiteralPath $open) -and ([string](Get-Item -LiteralPath $open).GetValue('')) -like '*evb-viewer-next.exe*') {
            throw "Next claimed the open command for $ext"
        }
    }
}

# Next is offered beside the default, never as the default.
$capabilities = 'HKCU:\Software\com.evb.viewer.next\Capabilities'
$registered = 'HKCU:\Software\RegisteredApplications'
$listed = @(foreach ($ext in 'pdf','djvu','djv','jp2') {
    $offers = "HKCU:\Software\Classes\.$ext\OpenWithProgids"
    $command = "HKCU:\Software\Classes\EVBViewerNext.$ext\shell\open\command"
    if ((Test-Path -LiteralPath $offers) -and (Get-Item -LiteralPath $offers).GetValueNames() -contains "EVBViewerNext.$ext") { "$ext offer" }
    if (Test-Path -LiteralPath $command) {
        if ((Get-Item -LiteralPath $command).GetValue('') -ne ('"' + $Executable + '" "%1"')) { throw "Incorrect open command for $ext" }
        "$ext command"
    }
})
if ((Test-Path -LiteralPath $registered) -and (Get-Item -LiteralPath $registered).GetValue('EVB Viewer Next')) { $listed += 'default apps' }
if (Test-Path -LiteralPath $capabilities) { $listed += 'capabilities' }
$expected = if ($Version -eq 'absent') { 0 } else { 10 }
if ($listed.Count -ne $expected) { throw "Unexpected file type registration: $($listed -join ', ')" }

if ($Version -eq 'absent') {
    foreach ($path in @($install, $remove, $Executable, $Uninstaller)) {
        if (Test-Path -LiteralPath $path) { throw "Unexpected installation at $path" }
    }
    exit 0
}

$info = Get-Item -LiteralPath $remove
if ((Get-Item -LiteralPath $install).GetValue('InstallLocation') -ne $root -or
    $info.GetValue('DisplayVersion') -ne $Version -or
    $info.GetValue('UninstallString') -ne ('"' + $Uninstaller + '" /currentuser') -or
    $info.GetValue('QuietUninstallString') -ne ('"' + $Uninstaller + '" /currentuser /S') -or
    !(Test-Path -LiteralPath $Uninstaller -PathType Leaf)) {
    throw 'Incorrect per-user install directory, version or uninstall registration'
}
