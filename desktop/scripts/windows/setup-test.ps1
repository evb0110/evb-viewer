# Runs real setups on a disposable Windows computer and checks that the files a
# user keeps in the app folder survive: an update, a setup that is killed or cannot
# rename, a new app folder and the removal. Also checks what may start with
# administrator rights, and that a second administrator leaves the version of the
# first user alone.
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
function Invoke-Setup($file, $arguments, $expected = 0) {
    $process = Start-Setup $file $arguments
    $null = $process.Handle
    if (-not $process.WaitForExit(180000)) { $process.Kill($true); throw "Setup did not end: $arguments" }
    Assert ($process.ExitCode -eq $expected) "setup ended with $($process.ExitCode): $arguments"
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
    Assert ($null -eq (Value $runOnce "!$id-setup-all")) "$when left the repair entry with a question"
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

function Reset-Old {
    Invoke-Setup (Join-Path $app 'Uninstall EVB Viewer.exe') "/S /currentuser _?=$app"
    Assert-UserFiles $app 'The removal before the next step'
    Remove-Item -LiteralPath $app -Recurse -Force
    Invoke-Setup $old "/S /currentuser /D=$app"
    Add-UserFiles $app
}

# Killed when the new folder, the repair entry and the moved old folder appear.
# The first and the last start from the old version.
foreach ($moment in 'new folder', 'entry', 'old folder') {
    if ($moment -ne 'entry') {
        Reset-Old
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

# Neither the new nor the old folder can take the place of the app: a file of the
# new one is held open, and somebody else takes the name at the moment it is free.
Add-Type -TypeDefinition @'
using System.Runtime.InteropServices;
using System.Threading;
public static class NameTaker {
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)] static extern bool CreateDirectoryW(string path, System.IntPtr security);
    public static volatile bool Stop, Taken;
    public static void Start(string path) {
        Stop = Taken = false;
        var thread = new Thread(() => {
            while (!Stop) if (CreateDirectoryW(path, System.IntPtr.Zero)) {
                System.IO.File.WriteAllText(path + "\\intruder.txt", "not ours");
                Taken = true;
                return;
            }
        });
        thread.IsBackground = true;
        thread.Start();
    }
}
'@
Reset-Old
$process = Start-Setup $Setup '--updated /S /currentuser'
$null = $process.Handle
$held = $null
$watch = [Diagnostics.Stopwatch]::StartNew()
while (-not $held -and -not $process.HasExited -and $watch.Elapsed.TotalSeconds -lt 120) {
    foreach ($stage in [IO.Directory]::GetDirectories($root, 'app.new-*')) {
        try { $held = [IO.File]::Open("$stage\evb-engine.exe", 'Open', 'Read', 'ReadWrite') } catch { }
    }
}
Assert $held 'no file of the new folder could be held'
[NameTaker]::Start($app)
if (-not $process.WaitForExit(120000)) { $process.Kill($true); throw 'setup with a blocked folder did not end' }
[NameTaker]::Stop = $true
$held.Dispose()
Assert ([NameTaker]::Taken) 'the name of the app was never free'
Assert ($process.ExitCode -eq 2) "setup with a blocked folder ended with $($process.ExitCode)"
$aside = Value "HKCU:\$record" Aside
Assert ((Value "HKCU:\$record" Folder) -eq $app) 'setup forgot a replacement that has no complete app'
Assert ($aside -and (Value "HKCU:\$record\Folders" $aside) -eq $app) 'setup forgot the old folder'
foreach ($name in 'EVB Viewer.exe', 'ffmpeg.dll', 'resources\app.asar') {
    Assert (Test-Path -LiteralPath (Join-Path $aside $name)) "the old folder lost $name"
}
Assert-UserFiles $aside 'A blocked setup'
$entry = Value $runOnce "!$id-setup"
Assert ($entry -match '^"(.+?)" (.+)$') "unexpected repair entry $entry"
Invoke-Setup $Matches[1] $Matches[2]
Remove-ItemProperty -LiteralPath $runOnce -Name "!$id-setup" -ErrorAction SilentlyContinue
Assert-Installed $app 'The repair of a blocked setup'
Assert-UserFiles $app 'The repair of a blocked setup'
Assert (Test-Path -LiteralPath "$app\intruder.txt") 'the repair deleted a file of somebody else'
Remove-Item -LiteralPath "$app\intruder.txt"
Write-Host 'ok: neither folder could take the place of the app'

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

# The registered folder cannot be changed, so the old uninstaller would delete the
# real one. It must not run, and the old version stays complete.
$settings = "HKCU:\Software\$id"
$deny = [Security.AccessControl.RegistryAccessRule]::new(
    [Security.Principal.WindowsIdentity]::GetCurrent().User, 'SetValue', 'Deny')
$acl = Get-Acl -LiteralPath $settings
$acl.AddAccessRule($deny)
Set-Acl -LiteralPath $settings -AclObject $acl
Invoke-Setup $Setup "/S /currentuser /D=$second"
Assert ((Value $settings InstallLocation) -eq $first) 'the test did not protect the registered folder'
foreach ($name in 'EVB Viewer.exe', 'ffmpeg.dll', 'resources\app.asar', 'Uninstall EVB Viewer.exe') {
    Assert (Test-Path -LiteralPath (Join-Path $first $name)) "setup without a redirected uninstaller lost $name"
}
Assert-UserFiles $first 'Setup without a redirected uninstaller'
$acl = Get-Acl -LiteralPath $settings
$null = $acl.RemoveAccessRule($deny)
Set-Acl -LiteralPath $settings -AclObject $acl
Write-Host 'ok: the uninstaller could not be redirected'

Invoke-Setup $Setup "/S /currentuser /D=$second"
Assert-Installed $second 'Setup in another folder'
Assert-UserFiles $first 'Setup in another folder'
Assert ((Get-Leftovers $first).Count -eq 0) 'setup in another folder left a folder behind'
$left = @(Get-ChildItem -LiteralPath $first -Recurse -File | ForEach-Object { $_.FullName.Substring($first.Length + 1) })
Assert (-not (Compare-Object $left $userFiles)) "setup in another folder left: $($left -join ', ')"
Write-Host 'ok: another folder'

# The uninstaller of the old version fails, and something takes the name of its
# folder. The version stays aside, complete, until the next setup brings it back.
$moved = Join-Path $root 'moved'
$failing = Join-Path $second 'Uninstall EVB Viewer.exe'
$good = Join-Path $root 'uninstaller.exe'
Copy-Item -LiteralPath $failing $good
Copy-Item -LiteralPath "$env:SystemRoot\System32\where.exe" $failing -Force
Add-UserFiles $second
[NameTaker]::Start($second)
Invoke-Setup $Setup "/S /currentuser /D=$moved"
[NameTaker]::Stop = $true
Assert ([NameTaker]::Taken) 'the name of the old folder was never free'
Assert ((Value "HKCU:\Software\$id" InstallLocation) -eq $moved) 'setup beside a failing uninstaller is not registered'
$aside = @(Get-Leftovers $second)
Assert ($aside.Count -eq 1) 'the version whose uninstaller failed is gone'
$aside = $aside[0].FullName
Assert (Value "HKCU:\$record\Back" $aside) 'setup forgot that a version must return'
Assert ((Value "HKCU:\$record\Folders" $aside) -eq $second) 'setup forgot where a version must return to'
foreach ($name in 'EVB Viewer.exe', 'evb-engine.exe', 'vcruntime140.dll') {
    Assert (Test-Path -LiteralPath (Join-Path $aside $name)) "the version that must return lost $name"
}
Assert-UserFiles $aside 'A failed uninstaller'
Assert (Test-Path -LiteralPath "$second\intruder.txt") 'setup deleted a file of somebody else'
Remove-Item -LiteralPath $second -Recurse
Invoke-Setup $Setup '--updated /S /currentuser'
Assert-Installed $moved 'The setup after a failed uninstaller'
foreach ($name in 'EVB Viewer.exe', 'evb-engine.exe', 'vcruntime140.dll') {
    Assert (Test-Path -LiteralPath (Join-Path $second $name)) "the version that returned has no $name"
}
Assert ((Get-Leftovers $second).Count -eq 0) 'the version returned only in part'
Assert-UserFiles $second 'The way back'
Copy-Item -LiteralPath $good $failing -Force
Invoke-Setup $Setup "/S /currentuser /D=$second"
Assert-Installed $second 'Setup in the folder of the version that returned'
Assert (-not (Test-Path -LiteralPath (Join-Path $moved 'EVB Viewer.exe'))) 'the version in the other folder is still there'
Assert-UserFiles $second 'Setup in the folder of the version that returned'
Write-Host 'ok: a failed uninstaller and a blocked way back'

# A second administrator, whose tasks run with full rights in another session.
$person = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$password = [guid]::NewGuid().ToString() + 'aA1!'
$null = New-LocalUser -Name evbsecond -Password (ConvertTo-SecureString $password -AsPlainText -Force)
Add-LocalGroupMember -SID 'S-1-5-32-544' -Member evbsecond
function Invoke-AsSecond($file, $arguments) {
    $action = New-ScheduledTaskAction -Execute $file -Argument $arguments
    $null = Register-ScheduledTask -TaskName evbsecond -Action $action -User evbsecond -Password $password -RunLevel Highest -Force
    Start-ScheduledTask -TaskName evbsecond
    $watch = [Diagnostics.Stopwatch]::StartNew()
    # 267009: running, 267011: not run yet
    while (($result = (Get-ScheduledTaskInfo -TaskName evbsecond).LastTaskResult) -in 267009, 267011) {
        Assert ($watch.Elapsed.TotalSeconds -lt 180) 'the setup of the second administrator did not end'
        Start-Sleep -Milliseconds 300
    }
    Assert ($result -eq 0) "the setup of the second administrator ended with $result"
}
$machineOnce = 'HKEY_LOCAL_MACHINE\Software\Microsoft\Windows\CurrentVersion\RunOnce'
$machine = "HKLM:\$record"

# From one user to all users, killed once the entry is there. The entry starts a
# copy that only administrators can replace. The copy itself goes at the next
# Windows start or with the next setup.
Add-UserFiles $second
$third = Join-Path $env:ProgramFiles 'evb setup test\third'
$process = Start-Setup $Setup "/S /allusers /D=$third"
$watch = [Diagnostics.Stopwatch]::StartNew()
while (-not ($entry = [Microsoft.Win32.Registry]::GetValue($machineOnce, "!$id-setup", $null)) -and
    -not $process.HasExited -and $watch.Elapsed.TotalSeconds -lt 120) { }
Assert $entry 'setup for all users never wrote its entry'
$process.Kill($true)
$process.WaitForExit()
Assert ($entry -match '^"(.+?)" (.+)$') "unexpected repair entry $entry"
$copy, $arguments = $Matches[1], $Matches[2]
Assert ($copy.StartsWith("$env:ProgramFiles\")) "an all-users repair would start $copy"
$hash = (Get-FileHash -LiteralPath $Setup).Hash
Assert ((Get-FileHash -LiteralPath $copy).Hash -eq $hash) 'the copy of the setup differs'
Assert ((Value $machine Setup) -eq $hash) 'the record has another hash of the setup'
for ($path = $copy; $path; $path = Split-Path $path) {
    $acl = Get-Acl -LiteralPath $path
    # Everybody may create a folder in the root of a drive.
    $rights = if ($path.Length -le 3) { 0x500D0152 } else { 0x500D0156 }
    $trusted = '^(S-1-5-18|S-1-5-32-544|S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464)$'
    Assert ($acl.GetOwner([Security.Principal.SecurityIdentifier]).Value -match $trusted) "$path belongs to $($acl.Owner)"
    $others = $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]) | Where-Object {
        $_.AccessControlType -eq 'Allow' -and -not ($_.PropagationFlags -band 2) -and
        ([int]$_.FileSystemRights -band $rights) -and $_.IdentityReference.Value -notmatch $trusted
    }
    Assert (-not $others) "others can replace ${path}: $($others.IdentityReference -join ', ')"
}
Assert ((Value $machine User) -eq $person) 'the record does not name the first user'

# The second administrator signs in first. The version of the first user stays
# complete until that user runs a setup.
Invoke-AsSecond $copy $arguments
Remove-ItemProperty -LiteralPath "Registry::$machineOnce" -Name "!$id-setup" -ErrorAction SilentlyContinue
Assert ((Value "HKLM:\Software\$id" InstallLocation) -eq $third) 'the repair did not register the app for all users'
Assert (Test-Path -LiteralPath (Join-Path $third 'EVB Viewer.exe')) 'the repair left no app for all users'
foreach ($name in 'EVB Viewer.exe', 'evb-engine.exe', 'Uninstall EVB Viewer.exe') {
    Assert (Test-Path -LiteralPath (Join-Path $second $name)) "a second administrator removed $name of the first user"
}
Assert ((Value "HKCU:\Software\$id" InstallLocation) -eq $second) 'a second administrator changed the entries of the first user'
Assert ((Value "HKCU:\$uninstall" DisplayVersion) -eq $Version) 'a second administrator removed the entry of the first user'
Assert-UserFiles $second 'The repair of a second administrator'
Assert ((Value $machine User) -eq $person) 'the repair of a second administrator forgot the first user'
Write-Host 'ok: a second administrator leaves the first user alone'

# Explorer starts the part that removes the version of the user. With the rights of
# an administrator, as on a computer without UAC, that version must stay whole.
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class ShellRights {
    [DllImport("user32.dll")] static extern IntPtr GetShellWindow();
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
    [DllImport("kernel32.dll")] static extern IntPtr OpenProcess(uint access, bool inherit, uint process);
    [DllImport("advapi32.dll")] static extern bool OpenProcessToken(IntPtr process, uint access, out IntPtr token);
    [DllImport("advapi32.dll")] static extern bool GetTokenInformation(IntPtr token, int kind, out int value, int size, out int needed);
    // The handles stay open until this process ends.
    public static string Read() {
        uint id; IntPtr token; int elevated, needed;
        if (GetWindowThreadProcessId(GetShellWindow(), out id) == 0) return "no desktop";
        if (!OpenProcessToken(OpenProcess(0x1000, false, id), 8, out token)) return "unknown";
        if (!GetTokenInformation(token, 20, out elevated, 4, out needed)) return "unknown";
        return elevated == 0 ? "user" : "administrator";
    }
}
'@
$shell = [ShellRights]::Read()
Write-Host "rights of the desktop: $shell"
Assert ($shell -ne 'unknown') 'the rights of the desktop could not be read'
Invoke-Setup $Setup '--updated /S /allusers'
Assert-UserFiles $second 'Setup for all users'
if ($shell -ne 'user') {
    foreach ($name in 'EVB Viewer.exe', 'evb-engine.exe', 'Uninstall EVB Viewer.exe') {
        Assert (Test-Path -LiteralPath (Join-Path $second $name)) "setup with the rights of an administrator removed $name of the user"
    }
    Assert ((Value "HKCU:\Software\$id" InstallLocation) -eq $second) 'setup with the rights of an administrator changed the entries of the user'
    Assert ((Value $machine User) -eq $person) 'setup for all users forgot the version that stays'
    Write-Host 'ok: the version of the user stays without the rights of an ordinary user'
    # The user removes it, and the next setup for all users has nothing left to do.
    Invoke-Setup (Join-Path $second 'Uninstall EVB Viewer.exe') "/S /currentuser _?=$second"
    Invoke-Setup $Setup '--updated /S /allusers'
    Assert-UserFiles $second 'The removal by the user'
}
Assert (-not (Test-Path -LiteralPath "HKCU:\$uninstall")) 'the version of the user is still registered'
Assert (-not (Test-Path -LiteralPath (Join-Path $second 'EVB Viewer.exe'))) 'the version of the user is still there'
Assert (-not (Test-Path -LiteralPath $combine)) 'the Combine command of the removed version is still there'
Assert-Installed $third 'Setup for all users' 'HKLM:'
Assert (-not (Test-Path -LiteralPath (Split-Path $copy))) 'the copy of the setup is still there'
Write-Host 'ok: one user to all users'

# For all users, the Combine command of another version of a user stays.
$elsewhere = '"C:\Elsewhere\EVB Viewer.exe" %*'
New-Item -Force $combine | Out-Null
Set-ItemProperty -LiteralPath $combine -Name '(default)' -Value $elsewhere
New-Item -Force $machine | Out-Null
Set-ItemProperty -LiteralPath $machine -Name Folder -Value $third
Invoke-Setup $Setup '--evb-repair --updated /S /allusers'
Assert-Installed $third 'A repair for all users' 'HKLM:'
Assert ((Value $combine '') -eq $elsewhere) 'a repair for all users changed the Combine command of another version'
$shared = Value $combine.Replace('HKCU:', 'HKLM:') ''
Assert ($shared -eq "`"$third\EVB Viewer.exe`" --combine `"%1`"") "the Combine command for all users is $shared"

# Both kinds of installation are registered. The launcher names the scope, and
# only that one is updated.
$own = Join-Path $root 'own'
Invoke-Setup $old "/S /currentuser /D=$own"
$marker = Join-Path $third 'ffmpeg.dll'
Set-Content -LiteralPath $marker -Value 'a file of the old version'
Invoke-Setup $Setup "--updated /S /currentuser /D=$own"
Assert-Installed $own 'The update of one of two installations'
Assert ((Value "HKLM:\Software\$id" InstallLocation) -eq $third) 'the update for one user changed the installation for all users'
Assert (Test-Path -LiteralPath $marker) 'the update for one user replaced the installation for all users'
Invoke-Setup (Join-Path $own 'Uninstall EVB Viewer.exe') "/S /currentuser _?=$own"
Invoke-Setup $Setup "--updated /S /allusers /D=$third"
Assert-Installed $third 'The update for all users in its folder' 'HKLM:'
Write-Host 'ok: the launcher updates the installation it was started from'
New-Item -Force $combine | Out-Null
Set-ItemProperty -LiteralPath $combine -Name '(default)' -Value $elsewhere

Invoke-Setup (Join-Path $third 'Uninstall EVB Viewer.exe') "/S /allusers _?=$third"
Assert ((Value $combine '') -eq $elsewhere) 'the removal for all users changed the Combine command of another version'
Assert (-not (Test-Path -LiteralPath $combine.Replace('HKCU:', 'HKLM:'))) 'the removal left the Combine command for all users'
Write-Host 'ok: all users'

# Everybody may write to the folder above the app. Nothing may start with
# administrator rights by itself, and the change is finished after a question.
$open = Join-Path $root 'open\app'
New-Item -ItemType Directory -Force (Split-Path $open) | Out-Null
icacls (Split-Path $open) /grant '*S-1-5-32-545:(OI)(CI)M' | Out-Null
Assert ($LASTEXITCODE -eq 0) 'the folder could not be opened to everybody'
Invoke-Setup $old "/S /allusers /D=$open"
Add-UserFiles $open
$process = Start-Setup $Setup '--updated /S /allusers'
$watch = [Diagnostics.Stopwatch]::StartNew()
$elevated = $null
while (-not $elevated -and -not $process.HasExited -and $watch.Elapsed.TotalSeconds -lt 120 -and
    [IO.Directory]::GetDirectories((Split-Path $open), 'app.old-*').Length -eq 0) {
    $elevated = [Microsoft.Win32.Registry]::GetValue($machineOnce, "!$id-setup", $null)
}
$process.Kill($true)
$process.WaitForExit()
Assert (-not $elevated) "Windows would start this without a question: $elevated"
Assert ($null -eq [Microsoft.Win32.Registry]::GetValue($machineOnce, "!$id-setup", $null)) 'an entry with administrator rights is there'
Assert ((Value $machine Folder) -eq $open) 'setup in an open folder has no record'
$aside = @(Get-Leftovers $open | Where-Object Name -Match '\.old-')
Assert ($aside.Count -eq 1) 'setup in an open folder never moved the old version'
Assert-UserFiles $aside[0].FullName 'A kill in an open folder'
$entry = Value $runOnce "!$id-setup-all"
Assert ($entry -match '^"(.+?)" (.+)$') "unexpected entry with a question $entry"
Assert ($Matches[1].Replace('/', '\') -eq $Setup.Replace('/', '\')) "the entry with a question starts $($Matches[1])"
Invoke-Setup $Matches[1] $Matches[2]
Remove-ItemProperty -LiteralPath $runOnce -Name "!$id-setup-all" -ErrorAction SilentlyContinue
Assert-Installed $open 'The setup after a kill in an open folder' 'HKLM:'
Assert-UserFiles $open 'The setup after a kill in an open folder'
Write-Host 'ok: a folder that everybody can write to'
