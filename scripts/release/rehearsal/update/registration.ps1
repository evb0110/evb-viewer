param([string]$Directory, [string]$Version)
$ErrorActionPreference = 'Stop'
if ($env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:EVB_INSTALLED_UPDATE_CHECK -ne 'true') {
    throw 'Expected a hosted update job'
}
# The 1245 sign-in check is specific to all-users setup. This job uses
# current-user setup and must still drive a real window in its own session.
$id = 'b68c769c-a90b-5bb3-99a0-27aba9c7c4f1'
$uninstall = "Software\Microsoft\Windows\CurrentVersion\Uninstall\$id"
if ((Test-Path "HKLM:\Software\$id") -or (Test-Path "HKLM:\$uninstall")) { throw 'Unexpected machine installation' }
if ($Version -eq 'absent') {
    if ((Test-Path "HKCU:\Software\$id") -or (Test-Path "HKCU:\$uninstall")) { throw 'Existing installation' }
} elseif ((Get-ItemProperty "HKCU:\Software\$id").InstallLocation -ne $Directory -or
          (Get-ItemProperty "HKCU:\$uninstall").DisplayVersion -ne $Version) {
    throw 'Wrong installed version or scope'
}
