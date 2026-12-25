//! The freedesktop Secret Service over D-Bus (GNOME Keyring, KWallet's
//! bridge, KeePassXC), through the zbus the toolkit already links. Items
//! carry `service`, `account` and `application` attributes, in the
//! collection the `default` alias names, which is created when a fresh
//! service has none. A locked collection, or a creation that needs a prompt,
//! is reported as unavailable instead of raising one.
use super::{Credentials, Failure, limited::LIMIT};
use std::{collections::HashMap, time::Duration};
use zbus::{
    Connection,
    connection::Builder,
    zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value},
};

pub struct SecretService;

const NAME: &str = "org.freedesktop.secrets";
const SERVICE: &str = "org.freedesktop.Secret.Service";

type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

fn failed(error: zbus::Error) -> Failure {
    match &error {
        zbus::Error::MethodError(name, ..) if name.as_str().ends_with("IsLocked") => {
            Failure::Unavailable("the keyring is locked".into())
        }
        zbus::Error::MethodError(name, ..) if name.as_str().ends_with("AccessDenied") => {
            Failure::Denied
        }
        zbus::Error::MethodError(name, ..)
            if name.as_str().ends_with("Cancelled") || name.as_str().ends_with("Dismissed") =>
        {
            Failure::Cancelled
        }
        zbus::Error::MethodError(name, ..) if name.as_str().ends_with("ServiceUnknown") => {
            Failure::Unavailable("no Secret Service is running".into())
        }
        zbus::Error::InputOutput(_) | zbus::Error::Address(_) => {
            Failure::Unavailable("no session D-Bus".into())
        }
        _ => Failure::Failed(error.to_string()),
    }
}

/// The answer to a whole call, from the connection to the close. A service that hangs would hold the
/// thread of all calls for good.
fn within<T>(
    limit: Duration,
    call: impl Future<Output = Result<T, Failure>>,
) -> Result<T, Failure> {
    futures_lite::future::block_on(futures_lite::future::or(call, async {
        async_io::Timer::after(limit).await;
        Err(super::limited::unanswered())
    }))
}

struct Session {
    connection: Connection,
    path: OwnedObjectPath,
}

impl Session {
    async fn open(address: Builder<'_>) -> Result<Self, Failure> {
        let connection = address.build().await.map_err(failed)?;
        let reply = connection
            .call_method(
                Some(NAME),
                "/org/freedesktop/secrets",
                Some(SERVICE),
                "OpenSession",
                &("plain", Value::from("")),
            )
            .await
            .map_err(failed)?;
        let (_, path): (OwnedValue, OwnedObjectPath) =
            reply.body().deserialize().map_err(failed)?;
        Ok(Self { connection, path })
    }

    async fn find(&self, service: &str, account: &str) -> Result<Option<OwnedObjectPath>, Failure> {
        let attributes = HashMap::from([
            ("service", service),
            ("account", account),
            ("application", "evb-viewer"),
        ]);
        let reply = self
            .connection
            .call_method(
                Some(NAME),
                "/org/freedesktop/secrets",
                Some(SERVICE),
                "SearchItems",
                &(attributes,),
            )
            .await
            .map_err(failed)?;
        let (unlocked, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) =
            reply.body().deserialize().map_err(failed)?;
        if unlocked.is_empty() && !locked.is_empty() {
            return Err(Failure::Unavailable("the keyring is locked".into()));
        }
        Ok(unlocked.into_iter().next())
    }

    /// The answer is known by now, and the end of the connection closes the session too: a service
    /// that hangs here gets a moment only.
    async fn close(self) {
        let closed = async {
            let _ = self
                .connection
                .call_method(
                    Some(NAME),
                    &self.path,
                    Some("org.freedesktop.Secret.Session"),
                    "Close",
                    &(),
                )
                .await;
        };
        futures_lite::future::or(closed, async {
            async_io::Timer::after(Duration::from_secs(2)).await;
        })
        .await;
    }
}

impl Session {
    /// The `default` collection, created when the service has none yet.
    async fn collection(&self) -> Result<OwnedObjectPath, Failure> {
        let reply = self
            .connection
            .call_method(
                Some(NAME),
                "/org/freedesktop/secrets",
                Some(SERVICE),
                "ReadAlias",
                &("default",),
            )
            .await
            .map_err(failed)?;
        let existing: OwnedObjectPath = reply.body().deserialize().map_err(failed)?;
        if existing.as_str() != "/" {
            return Ok(existing);
        }
        let properties = HashMap::from([(
            "org.freedesktop.Secret.Collection.Label",
            Value::from("Login"),
        )]);
        let reply = self
            .connection
            .call_method(
                Some(NAME),
                "/org/freedesktop/secrets",
                Some(SERVICE),
                "CreateCollection",
                &(properties, "default"),
            )
            .await
            .map_err(failed)?;
        let (created, prompt): (OwnedObjectPath, OwnedObjectPath) =
            reply.body().deserialize().map_err(failed)?;
        prompted(&prompt)?;
        Ok(created)
    }
}

fn prompted(prompt: &OwnedObjectPath) -> Result<(), Failure> {
    if prompt.as_str() == "/" {
        Ok(())
    } else {
        Err(Failure::Unavailable("the keyring is locked".into()))
    }
}

impl Credentials for SecretService {
    fn get(&self, service: &str, account: &str) -> Result<Option<String>, Failure> {
        within(LIMIT, async {
            let session = Session::open(Builder::session().map_err(failed)?).await?;
            let result = async {
                let Some(item) = session.find(service, account).await? else {
                    return Ok(None);
                };
                let reply = session
                    .connection
                    .call_method(
                        Some(NAME),
                        "/org/freedesktop/secrets",
                        Some(SERVICE),
                        "GetSecrets",
                        &(vec![item.clone()], &session.path),
                    )
                    .await
                    .map_err(failed)?;
                let secrets: HashMap<OwnedObjectPath, Secret> =
                    reply.body().deserialize().map_err(failed)?;
                match secrets.get(&item) {
                    Some((_, _, value, _)) => String::from_utf8(value.clone())
                        .map(Some)
                        .map_err(|_| Failure::Failed("secret is not text".into())),
                    None => Ok(None),
                }
            }
            .await;
            session.close().await;
            result
        })
    }

    fn set(&self, service: &str, account: &str, label: &str, secret: &str) -> Result<(), Failure> {
        within(LIMIT, async {
            let session = Session::open(Builder::session().map_err(failed)?).await?;
            let result = async {
                let attributes = HashMap::from([
                    ("service", service),
                    ("account", account),
                    ("application", "evb-viewer"),
                ]);
                let properties = HashMap::from([
                    ("org.freedesktop.Secret.Item.Label", Value::from(label)),
                    (
                        "org.freedesktop.Secret.Item.Attributes",
                        Value::from(attributes),
                    ),
                ]);
                let value = (
                    ObjectPath::from(&session.path),
                    Vec::<u8>::new(),
                    secret.as_bytes().to_vec(),
                    "text/plain; charset=utf8",
                );
                let collection = session.collection().await?;
                let reply = session
                    .connection
                    .call_method(
                        Some(NAME),
                        &collection,
                        Some("org.freedesktop.Secret.Collection"),
                        "CreateItem",
                        &(properties, value, true),
                    )
                    .await
                    .map_err(failed)?;
                let (_, prompt): (OwnedObjectPath, OwnedObjectPath) =
                    reply.body().deserialize().map_err(failed)?;
                prompted(&prompt)
            }
            .await;
            session.close().await;
            result
        })
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), Failure> {
        within(LIMIT, async {
            let session = Session::open(Builder::session().map_err(failed)?).await?;
            let result = async {
                let Some(item) = session.find(service, account).await? else {
                    return Ok(());
                };
                let reply = session
                    .connection
                    .call_method(
                        Some(NAME),
                        &item,
                        Some("org.freedesktop.Secret.Item"),
                        "Delete",
                        &(),
                    )
                    .await
                    .map_err(failed)?;
                let prompt: OwnedObjectPath = reply.body().deserialize().map_err(failed)?;
                prompted(&prompt)
            }
            .await;
            session.close().await;
            result
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_service_that_never_answers_ends_the_call() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("bus");
        // Takes the connection and says nothing.
        let _bus = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let address = format!("unix:path={}", socket.display());
        let opened = within(Duration::from_millis(50), async {
            Session::open(Builder::address(address.as_str()).map_err(failed)?).await
        });
        assert_eq!(opened.err(), Some(super::super::limited::unanswered()));
    }
}
