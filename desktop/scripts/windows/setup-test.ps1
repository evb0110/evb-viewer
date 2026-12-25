# Runs real setups on a disposable Windows computer and checks that the files a
# user keeps in the app folder survive: an update, a setup that is killed, a new
# app folder and the removal.
param([Parameter(Mandatory)][string]$Setup, [Parameter(Mandatory)][string]$Version)
$ErrorActionPreference = 'Stop'
if ($env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:RUNNER_OS -ne 'Windows') { throw 'Expected a disposable Windows runner' }

$oldVersion = '0.1.637'
$oldHash = '6b96bb11eb4cb6fbbac4f0c7fb973913916f466e44cba2edcc96e12edf64ffc5'
$id = 'b68c769c-a90b-5bb3-99a0-27aba9c7c4f1'
$uninstall = "Software\Microsoft\Windows\CurrentVersion\Uninstall\$id"
$record = "Software\$id-setup"
$runOnce = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\RunOnce'
$combine = 'HKCU:\Software\Classes\SystemFileAssociations\image\shell\EVBViewer.CombineToPdf\command'
$root = Join-Path $env:RUNNER_TEMP 'evb setup test'
$log = Join-Path $env:TEMP 'evb-viewer-setup.log'
New-Item -ItemType Directory -Force $root | Out-Null

function Assert($condition, $text) { if (-not $condition) { throw "Failed: $text" } }
function Value($key, $name) { if (Test-Path -LiteralPath $key) { (Get-Item -LiteralPath $key).GetValue($name) } }

# /D must come last and takes no quotes.
function Start-Setup($file, $arguments) { Start-Process -FilePath $file -ArgumentList $arguments -PassThru }
function Invoke-Setup($file, $arguments) {
    $process = Start-Setup $file $arguments
    $null = $process.Handle
    if (-not $process.WaitForExit(180000)) { $process.Kill($true); throw "Setup did not end: $arguments" }
    Assert ($process.ExitCode -eq 0) "setup ended with $($process.ExitCode): $arguments"
}

# One file at the top, one in resources, one deeper than the new version has
# folders, and a folder of the user.
$userFiles = 'My notes.txt', 'resources\My scan.pdf', 'resources\evb-engine\win32-x64\mine.txt', 'My folder\resources.pak'
function Add-UserFiles($folder) {
    foreach ($name in $userFiles) {
        $file = Join-Path $folder $name
        New-Item -ItemType Directory -Force (Split-Path $file) | Out-Null
        Set-Content -LiteralPath $file -Value "$name of the user" -Encoding utf8
    }
}
function Assert-UserFiles($folder, $when) {
    foreach ($name in $userFiles) {
        $file = Join-Path $folder $name
        Assert (Test-Path -LiteralPath $file) "$when lost $file"
        Assert ((Get-Content -LiteralPath $file -Raw).Trim() -eq "$name of the user") "$when changed $file"
    }
}
function Get-Leftovers($folder) {
    @(Get-ChildItem -LiteralPath (Split-Path $folder) -Directory |
        Where-Object { $_.Name -match ('^' + [regex]::Escape((Split-Path $folder -Leaf)) + '\.(new|old)-') })
}
function Assert-Installed($folder, $when, $hive = 'HKCU:') {
    foreach ($name in 'EVB Viewer.exe', 'evb-engine.exe', 'vcruntime140.dll', 'Uninstall EVB Viewer.exe', 'resources\THIRD-PARTY-NOTICES.txt') {
        Assert (Test-Path -LiteralPath (Join-Path $folder $name)) "$when has no $name"
    }
    foreach ($name in 'ffmpeg.dll', 'locales', 'resources\app.asar') {
        Assert (-not (Test-Path -LiteralPath (Join-Path $folder $name))) "$when kept $name of the old version"
    }
    Assert ((Value "$hive\$uninstall" DisplayVersion) -eq $Version) "$when is not registered as $Version"
    Assert ((Value "$hive\Software\$id" InstallLocation) -eq $folder) "$when is registered in another folder"
    Assert ((Get-Leftovers $folder).Count -eq 0) "$when left a folder behind"
    Assert (-not (Test-Path -LiteralPath "$hive\$record")) "$when left its record"
    Assert ($null -eq (Value $runOnce "!$id-setup")) "$when left the repair entry"
}

$old = Join-Path $root 'old-setup.exe'
curl.exe -sSfL --retry 3 -o $old "https://github.com/evb0110/evb-viewer/releases/download/v$oldVersion/EVB-Viewer-$oldVersion-x64-setup.exe"
Assert ($LASTEXITCODE -eq 0) 'download of the old setup'
Assert ((Get-FileHash -LiteralPath $old -Algorithm SHA256).Hash -eq $oldHash) 'the old setup has another hash'

$app = Join-Path $root 'app'
Invoke-Setup $old "/S /currentuser /D=$app"
Assert (Test-Path -LiteralPath (Join-Path $app 'ffmpeg.dll')) 'the old version is not in place'
Add-UserFiles $app
Invoke-Setup $Setup '--updated /S /currentuser'
Assert-Installed $app 'The update'
Assert-UserFiles $app 'The update'
Write-Host "ok: update from $oldVersion"

# Killed when the new folder, the repair entry and the moved old folder appear.
# The first and the last start from the old version.
foreach ($moment in 'new folder', 'entry', 'old folder') {
    if ($moment -ne 'entry') {
        Invoke-Setup (Join-Path $app 'Uninstall EVB Viewer.exe') "/S /currentuser _?=$app"
        Assert-UserFiles $app 'The removal before the next step'
        Remove-Item -LiteralPath $app -Recurse -Force
        Invoke-Setup $old "/S /currentuser /D=$app"
        Add-UserFiles $app
    }
    $process = Start-Setup $Setup '--updated /S /currentuser'
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $seen = $false
    while (-not $seen -and -not $process.HasExited -and $watch.Elapsed.TotalSeconds -lt 120) {
        $seen = switch ($moment) {
            'new folder' { [IO.Directory]::GetDirectories($root, 'app.new-*').Length -gt 0 }
            'entry' { $null -ne [Microsoft.Win32.Registry]::GetValue('HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\RunOnce', "!$id-setup", $null) }
            'old folder' { [IO.Directory]::GetDirectories($root, 'app.old-*').Length -gt 0 }
        }
    }
    Assert $seen "setup never reached: $moment"
    $process.Kill($true)
    $process.WaitForExit()

    $aside = @(Get-Leftovers $app | Where-Object Name -Match '\.old-')
    $complete = @($app) + @($aside.FullName) | Where-Object { $_ -and (Test-Path -LiteralPath (Join-Path $_ 'EVB Viewer.exe')) }
    Assert ($complete.Count -gt 0) "a kill at '$moment' left no app"
    foreach ($name in $userFiles) {
        $kept = @($app) + @($aside.FullName) | Where-Object { $_ -and (Test-Path -LiteralPath (Join-Path $_ $name)) }
        Assert ($kept.Count -gt 0) "a kill at '$moment' lost $name"
    }
    Write-Host "killed at '$moment': $((Get-ChildItem -LiteralPath $root -Directory).Name -join ', ')"

    # What Windows does at the next sign-in. Without the entry the user updates again.
    $entry = Value $runOnce "!$id-setup"
    if ($entry) {
        Assert ($entry -match '^"(.+?)" (.+)$') "unexpected repair entry $entry"
        Invoke-Setup $Matches[1] $Matches[2]
        Remove-ItemProperty -LiteralPath $runOnce -Name "!$id-setup" -ErrorAction SilentlyContinue
    } else {
        Assert ($moment -eq 'new folder') "no repair entry at '$moment'"
        Invoke-Setup $Setup '--updated /S /currentuser'
    }
    Assert-Installed $app "The setup after a kill at '$moment'"
    Assert-UserFiles $app "The setup after a kill at '$moment'"
    Write-Host "ok: killed at '$moment'"
}

# An older folder that could not be cleared: its record outlives the new one, and
# a user file whose name is taken stays there.
$stuck = "$app.old-0000BEEF"
New-Item -ItemType Directory -Force "$stuck\resources" | Out-Null
Set-Content -LiteralPath "$stuck\My notes.txt" -Value 'the older notes'
Set-Content -LiteralPath "$stuck\resources\Older scan.pdf" -Value 'the older scan'
Set-Content -LiteralPath "$stuck\ffmpeg.dll" -Value 'shipped'
New-Item -Force "HKCU:\$record\Folders" | Out-Null
Set-ItemProperty -LiteralPath "HKCU:\$record\Folders" -Name $stuck -Value $app
Invoke-Setup $Setup '--updated /S /currentuser'
Assert-UserFiles $app 'An update beside an older folder'
Assert ((Get-Content -LiteralPath "$stuck\My notes.txt") -eq 'the older notes') 'the older notes are gone'
Assert ((Get-Content -LiteralPath "$app\resources\Older scan.pdf") -eq 'the older scan') 'the older scan did not return'
Assert (-not (Test-Path -LiteralPath "$stuck\ffmpeg.dll")) 'a shipped file stayed in the older folder'
Assert ((Value "HKCU:\$record\Folders" $stuck) -eq $app) 'the older folder lost its record'
Assert ((Get-Content -LiteralPath $log -Raw).Contains($stuck)) 'the older folder is not in the log'
Remove-Item -LiteralPath $stuck -Recurse -Force
Invoke-Setup $Setup '--updated /S /currentuser'
Assert-Installed $app 'The update after the older folder is gone'
Write-Host 'ok: older folder'

# The removal leaves the files of the user and nothing else.
Invoke-Setup (Join-Path $app 'Uninstall EVB Viewer.exe') "/S /currentuser _?=$app"
Assert-UserFiles $app 'The removal'
$left = @(Get-ChildItem -LiteralPath $app -Recurse -File | ForEach-Object { $_.FullName.Substring($app.Length + 1) })
$expected = @($userFiles) + 'resources\Older scan.pdf'
Assert (-not (Compare-Object $left $expected)) "the removal left: $($left -join ', ')"
Assert (-not (Test-Path -LiteralPath "HKCU:\$uninstall")) 'the removal left its entry'
Write-Host 'ok: removal'

# Another folder: the uninstaller of the old version must not reach these files.
$first = Join-Path $root 'first'
$second = Join-Path $root 'second'
Invoke-Setup $old "/S /currentuser /D=$first"
Add-UserFiles $first
Invoke-Setup $Setup "/S /currentuser /D=$second"
Assert-Installed $second 'Setup in another folder'
Assert-UserFiles $first 'Setup in another folder'
Assert ((Get-Leftovers $first).Count -eq 0) 'setup in another folder left a folder behind'
$left = @(Get-ChildItem -LiteralPath $first -Recurse -File | ForEach-Object { $_.FullName.Substring($first.Length + 1) })
Assert (-not (Compare-Object $left $userFiles)) "setup in another folder left: $($left -join ', ')"
Write-Host 'ok: another folder'

# From one user to all users, killed once the entry is there. The entry starts a
# copy that only administrators can replace, and the repair of the same user also
# removes the version of that user. The copy itself goes at the next Windows start
# or with the next setup.
Add-UserFiles $second
$third = Join-Path $root 'third'
$process = Start-Setup $Setup "/S /allusers /D=$third"
$machineOnce = 'HKEY_LOCAL_MACHINE\Software\Microsoft\Windows\CurrentVersion\RunOnce'
$watch = [Diagnostics.Stopwatch]::StartNew()
while (-not ($entry = [Microsoft.Win32.Registry]::GetValue($machineOnce, "!$id-setup", $null)) -and
    -not $process.HasExited -and $watch.Elapsed.TotalSeconds -lt 120) { }
Assert $entry 'setup for all users never wrote its entry'
$process.Kill($true)
$process.WaitForExit()
Assert ($entry -match '^"(.+?)" (.+)$') "unexpected repair entry $entry"
$copy, $arguments = $Matches[1], $Matches[2]
Assert ($copy.StartsWith("$env:ProgramFiles\")) "an all-users repair would start $copy"
Assert ((Get-FileHash -LiteralPath $copy).Hash -eq (Get-FileHash -LiteralPath $Setup).Hash) 'the copy of the setup differs'
$others = (Get-Acl -LiteralPath $copy).Access | Where-Object {
    $_.AccessControlType -eq 'Allow' -and ([int]$_.FileSystemRights -band 0x500D0156) -and
    $_.IdentityReference.Value -notmatch '^(NT AUTHORITY\\SYSTEM|BUILTIN\\Administrators|NT SERVICE\\TrustedInstaller)$'
}
Assert (-not $others) "others can replace the copy: $($others.IdentityReference -join ', ')"
Invoke-Setup $copy $arguments
Remove-ItemProperty -LiteralPath "Registry::$machineOnce" -Name "!$id-setup" -ErrorAction SilentlyContinue
Assert-UserFiles $second 'The repair for all users'
Assert (-not (Test-Path -LiteralPath "HKCU:\$uninstall")) 'the version of the user is still registered'
Assert (-not (Test-Path -LiteralPath (Join-Path $second 'EVB Viewer.exe'))) 'the version of the user is still there'
Invoke-Setup $Setup '--updated /S /allusers'
Assert-Installed $third 'Setup for all users' 'HKLM:'
Assert (-not (Test-Path -LiteralPath (Split-Path $copy))) 'the copy of the setup is still there'
Write-Host 'ok: one user to all users'

# In a repair for all users, the Combine command of another version stays.
New-Item -Force $combine | Out-Null
Set-ItemProperty -LiteralPath $combine -Name '(default)' -Value '"C:\Elsewhere\EVB Viewer.exe" %*'
New-Item -Force "HKLM:\$record" | Out-Null
Set-ItemProperty -LiteralPath "HKLM:\$record" -Name Folder -Value $third
Invoke-Setup $Setup '--evb-repair --updated /S /allusers'
Assert-Installed $third 'A repair for all users' 'HKLM:'
Assert (Test-Path -LiteralPath $combine) 'a repair for all users removed the Combine command of another version'
Write-Host 'ok: all users'
