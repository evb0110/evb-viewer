param([string]$Executable, [string]$Version)
$ErrorActionPreference = 'Stop'
if ($env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:RUNNER_OS -ne 'Windows' -or
    $env:EVB_RELEASE_DESKTOP -ne 'rehearsal' -or $env:EVB_RELEASE_DRY_RUN -ne 'true') {
    throw 'Expected a disposable Windows rehearsal runner'
}

# electron-builder UUID v5 for com.evb.viewer. A new ID loses the old directory.
$id = 'b68c769c-a90b-5bb3-99a0-27aba9c7c4f1'
$install = "HKCU:\Software\$id"
$remove = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$id"
$combine = 'HKCU:\Software\Classes\SystemFileAssociations\image\shell\EVBViewer.CombineToPdf'
$extensions = 'pdf','djvu','djv','jp2'
$root = Split-Path -Parent $Executable
$uninstaller = Join-Path $root 'Uninstall EVB Viewer.exe'

if ($Version -eq 'absent') {
    foreach ($path in @($install, $remove, $combine, $Executable, $uninstaller)) {
        if (Test-Path -LiteralPath $path) { throw "Found previous installation at $path" }
    }
    foreach ($ext in $extensions) {
        $open = "HKCU:\Software\Classes\$ext\shell\open\command"
        if ((Test-Path -LiteralPath $open) -and ([string](Get-Item -LiteralPath $open).GetValue('')).Contains($Executable)) {
            throw "Left EVB command for $ext"
        }
    }
    exit 0
}

$info = Get-Item -LiteralPath $remove
if ((Get-Item -LiteralPath $install).GetValue('InstallLocation') -ne $root -or
    $info.GetValue('DisplayVersion') -ne $Version -or
    $info.GetValue('UninstallString') -ne ('"' + $uninstaller + '" /currentuser') -or
    $info.GetValue('QuietUninstallString') -ne ('"' + $uninstaller + '" /currentuser /S') -or
    !(Test-Path -LiteralPath $uninstaller -PathType Leaf)) {
    throw 'Incorrect per-user install directory, version or uninstall registration'
}
if ((Get-Item -LiteralPath $combine).GetValue('Icon') -ne "$Executable,0" -or
    (Get-Item -LiteralPath $combine).GetValue('MultiSelectModel') -ne 'Player' -or
    (Get-Item -LiteralPath "$combine\command").GetValue('') -ne ('"' + $Executable + '" %*')) {
    throw 'Incorrect Combine to PDF registration'
}
foreach ($ext in $extensions) {
    $class = (Get-Item -LiteralPath "HKCU:\Software\Classes\.$ext").GetValue('')
    $command = (Get-Item -LiteralPath "HKCU:\Software\Classes\$class\shell\open\command").GetValue('')
    if ($class -ne $ext -or $command -notin @(($Executable + ' "%1"'), ('"' + $Executable + '" "%1"'))) {
        throw "Incorrect open command for $ext"
    }
}
