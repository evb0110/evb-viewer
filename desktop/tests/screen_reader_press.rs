//! Narrator and NVDA press a button through UI Automation's Invoke, from their own process. The
//! call reports success once the request is queued, so only what the button does proves the press.
#![cfg(windows)]

use std::{
    fs,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

struct Probe(Child);

impl Drop for Probe {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Finds the button whose name starts with "Width" in the process's window and invokes it once.
const PRESS: &str = r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$automation = [System.Windows.Automation.AutomationElement]
$scope = [System.Windows.Automation.TreeScope]
$process = New-Object System.Windows.Automation.PropertyCondition(
    $automation::ProcessIdProperty, [int]$env:EVB_PROBE_PID)
$buttons = New-Object System.Windows.Automation.PropertyCondition(
    $automation::ControlTypeProperty, [System.Windows.Automation.ControlType]::Button)
$deadline = (Get-Date).AddSeconds(90)
while ((Get-Date) -lt $deadline) {
    $window = $automation::RootElement.FindFirst($scope::Children, $process)
    if ($window) {
        foreach ($button in $window.FindAll($scope::Descendants, $buttons)) {
            if ($button.Current.Name.StartsWith('Width')) {
                $pattern = [System.Windows.Automation.InvokePattern]::Pattern
                $button.GetCurrentPattern($pattern).Invoke()
                Write-Output "invoked $($button.Current.Name)"
                exit 0
            }
        }
    }
    Start-Sleep -Milliseconds 250
}
Write-Output "no button; window found: $($null -ne $window)"
exit 1
"#;

#[test]
fn an_invoke_from_another_process_runs_the_button() {
    let home = tempfile::tempdir().unwrap();
    let log = home.path().join("probe.log");
    let probe = Probe(
        Command::new(env!("CARGO_BIN_EXE_evb-viewer-next"))
            .arg("--probe")
            .arg(&log)
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut press = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", PRESS])
        .env("EVB_PROBE_PID", probe.0.id().to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The script gives up after 90 seconds, but a UI Automation call can hang inside it.
    let deadline = Instant::now() + Duration::from_secs(120);
    while press.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            press.kill().unwrap();
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    let pressed = press.wait_with_output().unwrap();
    let read = || fs::read_to_string(&log).unwrap_or_default();
    assert!(
        pressed.status.success(),
        "no press was sent: {}{}\n{}",
        String::from_utf8_lossy(&pressed.stdout),
        String::from_utf8_lossy(&pressed.stderr),
        read()
    );

    let deadline = Instant::now() + Duration::from_secs(20);
    while !read().contains("button width") && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
    }
    assert!(
        read().contains("button width"),
        "the press reported success and the button did nothing:\n{}",
        read()
    );
}
