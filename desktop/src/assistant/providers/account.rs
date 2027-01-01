//! What a check of an instance learns besides its models: the version of its
//! CLI and who it is signed in as, as `assistantService.ts` reports them.
use super::{
    super::process::{Children, Line, Provider, Spec, receive_before},
    Driver, Instance, Launch, value,
};
use crate::assistant::chat::Notice;
use crate::shell::catalog::Strings;
use regex::Regex;
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Auth {
    /// The CLI did not say.
    #[default]
    Unknown,
    SignedOut,
    /// Signed in, with what the CLI calls the login.
    SignedIn(Option<String>),
    /// Requests go to the user's own API endpoint.
    Endpoint,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub version: Option<String>,
    pub auth: Auth,
    /// Account email reported by the CLI, when known.
    pub email: Option<String>,
    /// The resolved executable path that was probed, when known.
    pub program: Option<PathBuf>,
    /// The account directory the CLI was started with, if not its own default.
    pub home: Option<String>,
    pub checked: Instant,
}

impl Status {
    /// Known account email for disambiguating providers that share a maker and name.
    pub fn account_email(&self) -> Option<&str> {
        if self.auth == Auth::Endpoint {
            return None;
        }
        self.email
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| match &self.auth {
                Auth::SignedIn(Some(login)) if login.contains('@') => Some(login.as_str()),
                _ => None,
            })
    }

    /// How to sign in: with the CLI and the account directory this instance uses.
    pub fn sign_in_message(&self, instance: &Instance, strings: &Strings) -> String {
        sign_in(instance, self.program.as_deref(), self.home.as_deref()).render(strings)
    }
}

pub fn sign_in(instance: &Instance, program: Option<&Path>, home: Option<&str>) -> Notice {
    if has_secret_home(instance) {
        return Notice::new("dialogs.agentAssistant.signInConfiguredFolder", &[]);
    }
    let key = match (instance.driver, home.is_some()) {
        (Driver::Codex, false) => "dialogs.agentAssistant.codexSignIn",
        (Driver::Codex, true) => "dialogs.agentAssistant.codexSignInHome",
        (Driver::Claude, false) => "dialogs.agentAssistant.claudeSignIn",
        (Driver::Claude, true) => "dialogs.agentAssistant.claudeSignInHome",
        (Driver::Pi, false) => "dialogs.agentAssistant.piSignIn",
        (Driver::Pi, true) => "dialogs.agentAssistant.piSignInHome",
    };
    let command = match program.or(instance.binary_path.as_deref()) {
        None => instance.driver.id().to_owned(),
        Some(path) if cfg!(windows) => {
            format!("& '{}'", path.to_string_lossy().replace('\'', "''"))
        }
        Some(path) => format!("'{}'", path.to_string_lossy().replace('\'', r"'\''")),
    };
    Notice::new(
        key,
        &[
            ("command", &command),
            ("home", &format!("{:?}", home.unwrap_or_default())),
        ],
    )
}

/// `identifyAssistantExecutable`: what `--version` prints for this driver.
pub fn version(driver: Driver, launch: &Launch, cwd: &Path, within: &Children) -> Option<String> {
    let (lines, received) = mpsc::channel();
    let mut cli = Provider::spawn(
        Spec {
            diagnostics: launch.diagnostics.clone(),
            program: &launch.program,
            args: vec!["--version".into()],
            env: launch.env.clone(),
            cwd,
            within: Some(within),
        },
        lines,
    )
    .ok()?;
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut found = None;
    while let Ok(Line::Text(line)) = receive_before(&received, deadline) {
        found = read_version(driver, &line);
        if found.is_some() {
            break;
        }
    }
    cli.stop(Duration::ZERO);
    found
}

fn read_version(driver: Driver, line: &str) -> Option<String> {
    let pattern = match driver {
        Driver::Codex => r"(?i)\bcodex(?:-cli| CLI)?\s+(\d+\.\d+\.\d+)\b",
        Driver::Claude => r"\b(\d+\.\d+\.\d+)\s+\(Claude Code\)",
        Driver::Pi => r"^\s*v?(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)\s*$",
    };
    let version = Regex::new(pattern)
        .expect("a valid pattern")
        .captures(line)?;
    Some(version[1].to_owned())
}

pub(crate) fn home_var(driver: Driver) -> &'static str {
    match driver {
        Driver::Codex => "CODEX_HOME",
        Driver::Claude => "CLAUDE_CONFIG_DIR",
        Driver::Pi => "PI_CODING_AGENT_DIR",
    }
}

/// True when the instance's effective account folder comes from a secret-marked env entry.
pub(crate) fn has_secret_home(instance: &Instance) -> bool {
    if instance.home_path.is_some()
        || (instance.driver == Driver::Codex && instance.shadow_home_path.is_some())
    {
        return false;
    }
    let name = home_var(instance.driver);
    instance
        .environment
        .iter()
        .any(|entry| entry.secret && entry.name.eq_ignore_ascii_case(name))
}

/// The account directory in a launch's environment, omitted if marked secret.
pub fn home(instance: &Instance, launch: &Launch) -> Option<String> {
    if has_secret_home(instance) {
        return None;
    }
    let home = value(&launch.env, home_var(instance.driver))?
        .to_string_lossy()
        .trim()
        .to_owned();
    (!home.is_empty()).then_some(home)
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value[key].as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn is_endpoint(address: &str, own: &[&str]) -> bool {
    url::Url::parse(address).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some_and(|host| !own.contains(&host))
    })
}

/// Account email from a Codex `account/read` response, when known.
pub fn codex_email(account: &Value) -> Option<String> {
    text(&account["account"], "email").map(str::to_owned)
}

/// `account/read` and `config/read` of a Codex `app-server`.
pub fn codex(account: &Value, config: &Value) -> Auth {
    let config = &config["config"];
    let provider = text(config, "model_provider").unwrap_or("openai");
    let address = if provider == "openai" {
        text(config, "openai_base_url")
    } else {
        text(&config["model_providers"][provider], "base_url")
    };
    let known = &account["account"];
    let kind = text(known, "type");
    if kind.is_none() && account["requiresOpenaiAuth"] != false {
        return Auth::SignedOut;
    }
    if address.is_some_and(|a| is_endpoint(a, &["api.openai.com", "chatgpt.com"])) {
        return Auth::Endpoint;
    }
    Auth::SignedIn(match kind {
        Some("apiKey") => Some("OpenAI API Key".into()),
        Some("chatgpt") => Some(match text(known, "planType") {
            Some(plan) => {
                let (first, rest) = plan.split_at(plan.chars().next().map_or(0, char::len_utf8));
                format!("ChatGPT {}{rest}", first.to_uppercase())
            }
            None => "ChatGPT".into(),
        }),
        _ => None,
    })
}

/// `resolveClaudeProbeAuth`: starting proves nothing about the login.
pub fn claude(account: &Value, launch: &Launch) -> Auth {
    let address = value(&launch.env, "ANTHROPIC_BASE_URL").and_then(|v| v.to_str());
    if address.is_some_and(|a| is_endpoint(a.trim(), &["api.anthropic.com"])) {
        return Auth::Endpoint;
    }
    let email = text(account, "email").map(str::to_owned);
    if text(account, "apiProvider").is_some_and(|p| p != "firstParty") {
        return Auth::SignedIn(email);
    }
    let token = text(account, "tokenSource");
    let known = text(account, "apiKeySource").is_some_and(|key| key != "none")
        || email.is_some()
        || text(account, "subscriptionType").is_some();
    if known || token.is_some_and(|token| token != "none") {
        Auth::SignedIn(email)
    } else if token.is_some() {
        Auth::SignedOut
    } else {
        Auth::Unknown
    }
}

/// `isClaudeAuthErrorMessage` and `isPiNoModelsError`: a check that failed
/// because nobody is signed in.
pub fn is_signed_out(driver: Driver, error: &str) -> bool {
    let markers: &[&str] = match driver {
        Driver::Codex => &[],
        Driver::Claude => &[
            "invalid api key",
            "invalid x-api-key",
            "unauthorized",
            "(401)",
            "oauth token",
            "please run /login",
            "please log in",
            "not logged in",
            "no credentials",
            "login required",
            "authentication_error",
        ],
        Driver::Pi => &["no models available", "no api key found"],
    };
    let error = error.to_lowercase();
    markers.iter().any(|marker| error.contains(marker))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn launch(env: &[(&str, &str)]) -> Launch {
        Launch {
            diagnostics: Default::default(),
            program: "cli".into(),
            env: env.iter().map(|(k, v)| (k.into(), v.into())).collect(),
            launch_args: Vec::new(),
        }
    }

    fn named(name: &str) -> Auth {
        Auth::SignedIn(Some(name.into()))
    }

    #[test]
    fn each_cli_names_its_version_in_its_own_words() {
        let read = |driver, line: &str| read_version(driver, line);
        assert_eq!(
            read(Driver::Codex, "codex-cli 0.157.1").as_deref(),
            Some("0.157.1")
        );
        assert_eq!(
            read(Driver::Claude, "2.1.3 (Claude Code)").as_deref(),
            Some("2.1.3")
        );
        assert_eq!(
            read(Driver::Pi, "v0.9.0-beta.1").as_deref(),
            Some("0.9.0-beta.1")
        );
        assert_eq!(read(Driver::Claude, "codex-cli 0.157.1"), None);
        assert_eq!(read(Driver::Pi, "node 22.1.0"), None);
    }

    #[test]
    fn codex_reports_its_login_or_the_users_endpoint() {
        let none = json!({});
        let of = |account: Value| codex(&account, &none);
        assert_eq!(
            of(json!({"account": {"type": "chatgpt"}})),
            named("ChatGPT")
        );
        let plus = json!({"account": {"type": "chatgpt", "planType": "plus"}});
        assert_eq!(of(plus.clone()), named("ChatGPT Plus"));
        assert_eq!(
            of(json!({"account": {"type": "apiKey"}})),
            named("OpenAI API Key")
        );
        assert_eq!(
            of(json!({"account": null, "requiresOpenaiAuth": true})),
            Auth::SignedOut
        );
        assert_eq!(
            of(json!({"requiresOpenaiAuth": false})),
            Auth::SignedIn(None)
        );
        let config = |url: &str| {
            json!({"config": {"model_provider": "mine",
                "model_providers": {"mine": {"base_url": url}}}})
        };
        assert_eq!(
            codex(&plus, &config("https://proxy.example/v1")),
            Auth::Endpoint
        );
        assert_eq!(
            codex(&plus, &config("https://api.openai.com/v1")),
            named("ChatGPT Plus")
        );
    }

    #[test]
    fn claude_reports_a_login_only_with_evidence() {
        let of = |account: Value| claude(&account, &launch(&[]));
        assert_eq!(of(json!(null)), Auth::Unknown);
        assert_eq!(of(json!({"tokenSource": "none"})), Auth::SignedOut);
        assert_eq!(
            of(json!({"tokenSource": "none", "apiKeySource": "env"})),
            Auth::SignedIn(None)
        );
        assert_eq!(
            of(json!({"email": "me@example.test"})),
            named("me@example.test")
        );
        assert_eq!(of(json!({"apiProvider": "bedrock"})), Auth::SignedIn(None));
        let proxy = launch(&[("ANTHROPIC_BASE_URL", "http://localhost:1234")]);
        assert_eq!(claude(&json!(null), &proxy), Auth::Endpoint);
        assert!(is_signed_out(Driver::Claude, "Not logged in"));
        assert!(!is_signed_out(Driver::Claude, "Rate limit"));
    }

    #[test]
    fn sign_in_message_uses_resolved_program_and_absolute_home() {
        let strings = Strings::new(crate::shell::catalog::language("en"));
        let mut instance = Instance::slot(Driver::Codex, "codex");
        instance.binary_path = Some(PathBuf::from("~/bin/codex"));
        let status = Status {
            version: None,
            auth: Auth::SignedOut,
            email: None,
            program: Some(PathBuf::from(
                "/Applications/Codex.app/Contents/Resources/codex",
            )),
            home: Some("/abs/codex-home".into()),
            checked: Instant::now(),
        };
        let message = status.sign_in_message(&instance, &strings);
        assert!(
            message.contains("/Applications/Codex.app/Contents/Resources/codex"),
            "must use resolved program path, got: {message}"
        );
        assert!(
            !message.contains("~/bin/codex"),
            "must not emit unexpanded tilde path, got: {message}"
        );
        assert!(
            message.contains("CODEX_HOME set to \"/abs/codex-home\""),
            "must include absolute account home, got: {message}"
        );
    }

    #[test]
    fn secret_account_folder_is_omitted_from_home_and_sign_in_message() {
        let strings = Strings::new(crate::shell::catalog::language("en"));
        let mut instance = Instance::slot(Driver::Codex, "codex");
        instance.environment.push(super::super::EnvEntry {
            name: "CODEX_HOME".into(),
            value: None,
            secret: true,
            legacy_blob: false,
        });
        let launched = launch(&[("CODEX_HOME", "/secret/codex-home")]);
        assert_eq!(home(&instance, &launched), None);
        let status = Status {
            version: None,
            auth: Auth::SignedOut,
            email: None,
            program: Some(PathBuf::from("/usr/local/bin/codex")),
            home: Some("/secret/codex-home".into()),
            checked: Instant::now(),
        };
        let message = status.sign_in_message(&instance, &strings);
        assert!(
            !message.contains("/secret/codex-home"),
            "sign-in hint must not disclose secret account folder, got: {message}"
        );
        assert!(
            message.contains("account folder configured for this provider"),
            "{message}"
        );
        assert!(!message.contains("codex login"));
        // Explicitly configured non-secret home_path overrides the secret env var.
        instance.home_path = Some(PathBuf::from("/public/codex-home"));
        assert_eq!(
            home(&instance, &launch(&[("CODEX_HOME", "/public/codex-home")])).as_deref(),
            Some("/public/codex-home")
        );
    }
}
