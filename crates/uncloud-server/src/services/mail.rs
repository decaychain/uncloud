use std::{
    collections::HashSet,
    fmt,
    future::Future,
    io,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use async_imap::error::Error as ImapError;
use async_imap::types::{Capability, Flag};
use async_imap::{Client, Session};
use base64::Engine as _;
use chrono::{DateTime, Utc};
use futures::TryStreamExt;
use imap_proto::types::{BodyContentCommon, BodyParams, BodyStructure};
use kuchikiki::traits::TendrilSink;
use lettre::transport::smtp::{
    authentication::Credentials,
    client::{Tls, TlsParameters},
    response::Response,
};
use lettre::{
    message::{
        header::{ContentType, HeaderName, HeaderValue},
        Attachment, Mailbox, MultiPart, SinglePart,
    },
    AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
};
use mail_parser::{MessageParser, MimeHeaders, PartType};
use mongodb::bson::oid::ObjectId;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::client::TlsStream as RustlsTlsStream;
use tokio_rustls::rustls::{pki_types::ServerName, ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;
use uncloud_common::{MailConnectionTestResponse, MailSecurity};

use crate::error::{AppError, Result};
use crate::models::MailServerConfig;

const MAIL_OP_TIMEOUT: Duration = Duration::from_secs(30);
const MAIL_REMOTE_IMAGE_ATTR: &str = "data-uc-remote-src";

type ImapTlsStream = RustlsTlsStream<TcpStream>;

#[derive(Debug, Clone, Default)]
pub struct MailService {
    syncing_accounts: Arc<Mutex<HashSet<ObjectId>>>,
}

pub struct MailAccountSyncGuard {
    account_id: ObjectId,
    syncing_accounts: Arc<Mutex<HashSet<ObjectId>>>,
}

impl Drop for MailAccountSyncGuard {
    fn drop(&mut self) {
        let mut syncing = self
            .syncing_accounts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        syncing.remove(&self.account_id);
    }
}

impl MailService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn try_begin_account_sync(&self, account_id: ObjectId) -> Option<MailAccountSyncGuard> {
        let mut syncing = self
            .syncing_accounts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !syncing.insert(account_id) {
            return None;
        }
        Some(MailAccountSyncGuard {
            account_id,
            syncing_accounts: self.syncing_accounts.clone(),
        })
    }

    pub fn is_account_syncing(&self, account_id: ObjectId) -> bool {
        self.syncing_accounts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(&account_id)
    }

    pub async fn test_imap_password(
        &self,
        settings: &MailServerConfig,
        password: &str,
    ) -> Result<MailConnectionTestResponse> {
        let capabilities = match settings.security {
            MailSecurity::Tls => {
                let client = connect_imap_tls(settings, true).await?;
                test_imap_client(client, settings, password).await?
            }
            MailSecurity::StartTls => {
                let client = connect_imap_starttls(settings).await?;
                test_imap_client(client, settings, password).await?
            }
            MailSecurity::Plain => {
                let client = connect_imap_plain(settings).await?;
                test_imap_client(client, settings, password).await?
            }
        };

        Ok(MailConnectionTestResponse {
            ok: true,
            capabilities,
        })
    }

    pub async fn list_imap_mailboxes(
        &self,
        settings: &MailServerConfig,
        password: &str,
    ) -> Result<Vec<RemoteMailbox>> {
        match settings.security {
            MailSecurity::Tls => {
                let client = connect_imap_tls(settings, true).await?;
                list_imap_mailboxes(client, settings, password).await
            }
            MailSecurity::StartTls => {
                let client = connect_imap_starttls(settings).await?;
                list_imap_mailboxes(client, settings, password).await
            }
            MailSecurity::Plain => {
                let client = connect_imap_plain(settings).await?;
                list_imap_mailboxes(client, settings, password).await
            }
        }
    }

    pub async fn fetch_next_imap_message_summaries(
        &self,
        settings: &MailServerConfig,
        password: &str,
        folder_path: &str,
        previous_uid_validity: Option<u32>,
        lowest_synced_uid: Option<u32>,
        highest_synced_uid: Option<u32>,
        limit: u32,
    ) -> Result<RemoteMailboxSync> {
        match settings.security {
            MailSecurity::Tls => {
                let client = connect_imap_tls(settings, true).await?;
                fetch_next_imap_message_summaries(
                    client,
                    settings,
                    password,
                    folder_path,
                    previous_uid_validity,
                    lowest_synced_uid,
                    highest_synced_uid,
                    limit,
                )
                .await
            }
            MailSecurity::StartTls => {
                let client = connect_imap_starttls(settings).await?;
                fetch_next_imap_message_summaries(
                    client,
                    settings,
                    password,
                    folder_path,
                    previous_uid_validity,
                    lowest_synced_uid,
                    highest_synced_uid,
                    limit,
                )
                .await
            }
            MailSecurity::Plain => {
                let client = connect_imap_plain(settings).await?;
                fetch_next_imap_message_summaries(
                    client,
                    settings,
                    password,
                    folder_path,
                    previous_uid_validity,
                    lowest_synced_uid,
                    highest_synced_uid,
                    limit,
                )
                .await
            }
        }
    }

    pub async fn fetch_imap_message_body(
        &self,
        settings: &MailServerConfig,
        password: &str,
        folder_path: &str,
        uid: u32,
    ) -> Result<RemoteMessageBody> {
        match settings.security {
            MailSecurity::Tls => {
                let client = connect_imap_tls(settings, true).await?;
                fetch_imap_message_body(client, settings, password, folder_path, uid).await
            }
            MailSecurity::StartTls => {
                let client = connect_imap_starttls(settings).await?;
                fetch_imap_message_body(client, settings, password, folder_path, uid).await
            }
            MailSecurity::Plain => {
                let client = connect_imap_plain(settings).await?;
                fetch_imap_message_body(client, settings, password, folder_path, uid).await
            }
        }
    }

    pub async fn set_imap_message_flag(
        &self,
        settings: &MailServerConfig,
        password: &str,
        folder_path: &str,
        uid: u32,
        flag: RemoteMessageFlag,
        enabled: bool,
    ) -> Result<Vec<String>> {
        match settings.security {
            MailSecurity::Tls => {
                let client = connect_imap_tls(settings, true).await?;
                set_imap_message_flag(client, settings, password, folder_path, uid, flag, enabled)
                    .await
            }
            MailSecurity::StartTls => {
                let client = connect_imap_starttls(settings).await?;
                set_imap_message_flag(client, settings, password, folder_path, uid, flag, enabled)
                    .await
            }
            MailSecurity::Plain => {
                let client = connect_imap_plain(settings).await?;
                set_imap_message_flag(client, settings, password, folder_path, uid, flag, enabled)
                    .await
            }
        }
    }

    pub async fn set_imap_messages_flag(
        &self,
        settings: &MailServerConfig,
        password: &str,
        folder_path: &str,
        uids: &[u32],
        flag: RemoteMessageFlag,
        enabled: bool,
    ) -> Result<Vec<RemoteMessageFlags>> {
        match settings.security {
            MailSecurity::Tls => {
                let client = connect_imap_tls(settings, true).await?;
                set_imap_messages_flag(client, settings, password, folder_path, uids, flag, enabled)
                    .await
            }
            MailSecurity::StartTls => {
                let client = connect_imap_starttls(settings).await?;
                set_imap_messages_flag(client, settings, password, folder_path, uids, flag, enabled)
                    .await
            }
            MailSecurity::Plain => {
                let client = connect_imap_plain(settings).await?;
                set_imap_messages_flag(client, settings, password, folder_path, uids, flag, enabled)
                    .await
            }
        }
    }

    pub async fn mark_imap_folder_read(
        &self,
        settings: &MailServerConfig,
        password: &str,
        folder_path: &str,
    ) -> Result<()> {
        match settings.security {
            MailSecurity::Tls => {
                let client = connect_imap_tls(settings, true).await?;
                mark_imap_folder_read(client, settings, password, folder_path).await
            }
            MailSecurity::StartTls => {
                let client = connect_imap_starttls(settings).await?;
                mark_imap_folder_read(client, settings, password, folder_path).await
            }
            MailSecurity::Plain => {
                let client = connect_imap_plain(settings).await?;
                mark_imap_folder_read(client, settings, password, folder_path).await
            }
        }
    }

    pub async fn move_imap_message(
        &self,
        settings: &MailServerConfig,
        password: &str,
        source_folder_path: &str,
        uid: u32,
        destination_folder_path: &str,
    ) -> Result<()> {
        match settings.security {
            MailSecurity::Tls => {
                let client = connect_imap_tls(settings, true).await?;
                move_imap_message(
                    client,
                    settings,
                    password,
                    source_folder_path,
                    uid,
                    destination_folder_path,
                )
                .await
            }
            MailSecurity::StartTls => {
                let client = connect_imap_starttls(settings).await?;
                move_imap_message(
                    client,
                    settings,
                    password,
                    source_folder_path,
                    uid,
                    destination_folder_path,
                )
                .await
            }
            MailSecurity::Plain => {
                let client = connect_imap_plain(settings).await?;
                move_imap_message(
                    client,
                    settings,
                    password,
                    source_folder_path,
                    uid,
                    destination_folder_path,
                )
                .await
            }
        }
    }

    pub async fn move_imap_messages(
        &self,
        settings: &MailServerConfig,
        password: &str,
        source_folder_path: &str,
        uids: &[u32],
        destination_folder_path: &str,
    ) -> Result<()> {
        match settings.security {
            MailSecurity::Tls => {
                let client = connect_imap_tls(settings, true).await?;
                move_imap_messages(
                    client,
                    settings,
                    password,
                    source_folder_path,
                    uids,
                    destination_folder_path,
                )
                .await
            }
            MailSecurity::StartTls => {
                let client = connect_imap_starttls(settings).await?;
                move_imap_messages(
                    client,
                    settings,
                    password,
                    source_folder_path,
                    uids,
                    destination_folder_path,
                )
                .await
            }
            MailSecurity::Plain => {
                let client = connect_imap_plain(settings).await?;
                move_imap_messages(
                    client,
                    settings,
                    password,
                    source_folder_path,
                    uids,
                    destination_folder_path,
                )
                .await
            }
        }
    }

    pub async fn test_smtp_password(
        &self,
        settings: &MailServerConfig,
        password: &str,
    ) -> Result<MailConnectionTestResponse> {
        let tls = match settings.security {
            MailSecurity::Tls => Tls::Wrapper(smtp_tls_parameters(settings)?),
            MailSecurity::StartTls => Tls::Required(smtp_tls_parameters(settings)?),
            MailSecurity::Plain => Tls::None,
        };
        let transport = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&settings.host)
            .port(settings.port)
            .tls(tls)
            .credentials(Credentials::new(
                settings.username.clone(),
                password.to_string(),
            ))
            .timeout(Some(MAIL_OP_TIMEOUT))
            .build::<Tokio1Executor>();
        let connected = imap_timeout("SMTP connection test", transport.test_connection())
            .await?
            .map_err(|err| map_smtp_error(err, "SMTP connection test"))?;

        if !connected {
            return Err(AppError::Internal(
                "SMTP connection test did not complete successfully".into(),
            ));
        }

        Ok(MailConnectionTestResponse {
            ok: true,
            capabilities: Vec::new(),
        })
    }

    pub async fn send_smtp_message(
        &self,
        settings: &MailServerConfig,
        password: &str,
        message: RemoteOutgoingMessage,
    ) -> Result<RemoteSendResult> {
        let tls = match settings.security {
            MailSecurity::Tls => Tls::Wrapper(smtp_tls_parameters(settings)?),
            MailSecurity::StartTls => Tls::Required(smtp_tls_parameters(settings)?),
            MailSecurity::Plain => Tls::None,
        };
        let transport = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&settings.host)
            .port(settings.port)
            .tls(tls)
            .credentials(Credentials::new(
                settings.username.clone(),
                password.to_string(),
            ))
            .timeout(Some(MAIL_OP_TIMEOUT))
            .build::<Tokio1Executor>();
        let message_id = message.message_id.clone();
        let smtp_message = build_smtp_message(message)?;
        let raw_message = smtp_message.formatted();
        let response = imap_timeout(
            "SMTP send",
            transport.send_raw(smtp_message.envelope(), &raw_message),
        )
        .await?
        .map_err(|err| map_smtp_error(err, "SMTP send"))?;
        transport.shutdown().await;

        Ok(RemoteSendResult {
            message_id,
            response: smtp_response_text(&response),
            raw_message,
        })
    }

    pub async fn imap_message_exists_by_message_id(
        &self,
        settings: &MailServerConfig,
        password: &str,
        folder_path: &str,
        message_id: &str,
    ) -> Result<bool> {
        match settings.security {
            MailSecurity::Tls => {
                let client = connect_imap_tls(settings, true).await?;
                imap_message_exists_by_message_id(
                    client,
                    settings,
                    password,
                    folder_path,
                    message_id,
                )
                .await
            }
            MailSecurity::StartTls => {
                let client = connect_imap_starttls(settings).await?;
                imap_message_exists_by_message_id(
                    client,
                    settings,
                    password,
                    folder_path,
                    message_id,
                )
                .await
            }
            MailSecurity::Plain => {
                let client = connect_imap_plain(settings).await?;
                imap_message_exists_by_message_id(
                    client,
                    settings,
                    password,
                    folder_path,
                    message_id,
                )
                .await
            }
        }
    }

    pub async fn append_imap_message(
        &self,
        settings: &MailServerConfig,
        password: &str,
        folder_path: &str,
        raw_message: &[u8],
    ) -> Result<()> {
        match settings.security {
            MailSecurity::Tls => {
                let client = connect_imap_tls(settings, true).await?;
                append_imap_message(client, settings, password, folder_path, raw_message).await
            }
            MailSecurity::StartTls => {
                let client = connect_imap_starttls(settings).await?;
                append_imap_message(client, settings, password, folder_path, raw_message).await
            }
            MailSecurity::Plain => {
                let client = connect_imap_plain(settings).await?;
                append_imap_message(client, settings, password, folder_path, raw_message).await
            }
        }
    }
}

async fn imap_timeout<T, F>(operation: &'static str, future: F) -> Result<T>
where
    F: Future<Output = T>,
{
    timeout(MAIL_OP_TIMEOUT, future)
        .await
        .map_err(|_| AppError::ExternalTimeout(format!("{operation} timed out after 30s")))
}

async fn connect_imap_tcp(settings: &MailServerConfig) -> Result<TcpStream> {
    imap_timeout(
        "IMAP TCP connection",
        TcpStream::connect((settings.host.as_str(), settings.port)),
    )
    .await?
    .map_err(|e| map_io_provider_error(e, "IMAP TCP connection"))
}

async fn connect_imap_plain(settings: &MailServerConfig) -> Result<Client<TcpStream>> {
    let mut client = Client::new(connect_imap_tcp(settings).await?);
    read_imap_greeting(&mut client).await?;
    Ok(client)
}

async fn connect_imap_tls(
    settings: &MailServerConfig,
    read_greeting: bool,
) -> Result<Client<ImapTlsStream>> {
    let tcp = connect_imap_tcp(settings).await?;
    let tls = imap_timeout(
        "IMAP TLS handshake",
        mail_tls_connector()?.connect(mail_server_name(settings)?, tcp),
    )
    .await?
    .map_err(|e| {
        AppError::ExternalService(format!(
            "IMAP TLS handshake failed with the mail provider: {e}"
        ))
    })?;
    let mut client = Client::new(tls);
    if read_greeting {
        read_imap_greeting(&mut client).await?;
    }
    Ok(client)
}

async fn connect_imap_starttls(settings: &MailServerConfig) -> Result<Client<ImapTlsStream>> {
    let mut client = connect_imap_plain(settings).await?;
    imap_timeout(
        "IMAP STARTTLS",
        client.run_command_and_check_ok("STARTTLS", None),
    )
    .await?
    .map_err(|e| map_imap_command_error(e, "IMAP STARTTLS"))?;
    let tcp = client.into_inner();
    let tls = imap_timeout(
        "IMAP STARTTLS handshake",
        mail_tls_connector()?.connect(mail_server_name(settings)?, tcp),
    )
    .await?
    .map_err(|e| {
        AppError::ExternalService(format!(
            "IMAP STARTTLS handshake failed with the mail provider: {e}"
        ))
    })?;
    Ok(Client::new(tls))
}

fn mail_tls_connector() -> Result<TlsConnector> {
    static CONFIG: OnceLock<std::result::Result<Arc<ClientConfig>, String>> = OnceLock::new();

    let config = CONFIG.get_or_init(|| {
        let certs = rustls_native_certs::load_native_certs();
        let mut roots = RootCertStore::empty();
        let (valid, invalid) = roots.add_parsable_certificates(certs.certs);

        if !certs.errors.is_empty() {
            tracing::warn!(
                errors = certs.errors.len(),
                "some native TLS root certificates could not be loaded"
            );
        }
        if invalid > 0 {
            tracing::warn!(
                invalid,
                "some native TLS root certificates could not be parsed"
            );
        }
        if valid == 0 {
            let details = certs
                .errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ");
            let message = if details.is_empty() {
                "no native TLS root certificates were loaded".to_string()
            } else {
                format!("no native TLS root certificates were loaded: {details}")
            };
            return Err(message);
        }

        // Named explicitly: other dependencies enable a second provider, and
        // rustls then refuses to choose one by itself.
        let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Arc::new(config))
    });

    config
        .as_ref()
        .map(|config| TlsConnector::from(config.clone()))
        .map_err(|e| AppError::ExternalService(format!("IMAP TLS setup failed: {e}")))
}

fn mail_server_name(settings: &MailServerConfig) -> Result<ServerName<'static>> {
    ServerName::try_from(settings.host.clone()).map_err(|_| {
        AppError::Validation(format!(
            "IMAP host `{}` is not a valid TLS server name",
            settings.host
        ))
    })
}

async fn read_imap_greeting<T>(client: &mut Client<T>) -> Result<()>
where
    T: AsyncRead + AsyncWrite + Unpin + fmt::Debug + Send,
{
    imap_timeout("IMAP greeting", client.read_response())
        .await?
        .map_err(|e| map_io_provider_error(e, "IMAP greeting"))?;
    Ok(())
}

async fn login_imap_client<T>(
    client: Client<T>,
    settings: &MailServerConfig,
    password: &str,
) -> Result<Session<T>>
where
    T: AsyncRead + AsyncWrite + Unpin + fmt::Debug + Send,
{
    imap_timeout("IMAP login", client.login(&settings.username, password))
        .await?
        .map_err(|(e, _)| map_imap_login_error(e))
}

fn map_io_provider_error(err: io::Error, operation: &str) -> AppError {
    AppError::ExternalService(format!(
        "{operation} failed because the mail provider connection failed: {err}"
    ))
}

fn map_imap_login_error(err: ImapError) -> AppError {
    match err {
        ImapError::Bad(message) | ImapError::No(message) => AppError::BadRequest(format!(
            "IMAP authentication failed: provider rejected the username or password: {message}"
        )),
        other => map_imap_command_error(other, "IMAP login"),
    }
}

fn map_imap_command_error(err: ImapError, operation: &str) -> AppError {
    match err {
        ImapError::Bad(message) => AppError::BadRequest(format!(
            "{operation} rejected by the mail provider with BAD response: {message}"
        )),
        ImapError::No(message) => AppError::BadRequest(format!(
            "{operation} rejected by the mail provider with NO response: {message}"
        )),
        ImapError::Validate(err) => {
            AppError::BadRequest(format!("{operation} contains invalid IMAP input: {err}"))
        }
        ImapError::Io(err) => map_io_provider_error(err, operation),
        ImapError::ConnectionLost => AppError::ExternalService(format!(
            "{operation} failed because the mail provider connection was lost"
        )),
        ImapError::Parse(err) => AppError::ExternalService(format!(
            "{operation} failed because the mail provider returned an unexpected response: {err}"
        )),
        ImapError::Append => AppError::ExternalService(format!(
            "{operation} failed while appending the message to the mail provider"
        )),
        other => AppError::ExternalService(format!("{operation} failed: {other}")),
    }
}

async fn test_imap_client<T>(
    client: Client<T>,
    settings: &MailServerConfig,
    password: &str,
) -> Result<Vec<String>>
where
    T: AsyncRead + AsyncWrite + Unpin + fmt::Debug + Send,
{
    let mut session = login_imap_client(client, settings, password).await?;
    let capabilities = imap_timeout("IMAP CAPABILITY", session.capabilities())
        .await?
        .map_err(|e| map_imap_command_error(e, "IMAP CAPABILITY"))?
        .iter()
        .map(capability_name)
        .collect();
    let _ = session.logout().await;
    Ok(capabilities)
}

async fn list_imap_mailboxes<T>(
    client: Client<T>,
    settings: &MailServerConfig,
    password: &str,
) -> Result<Vec<RemoteMailbox>>
where
    T: AsyncRead + AsyncWrite + Unpin + fmt::Debug + Send,
{
    let mut session = login_imap_client(client, settings, password).await?;

    let names_stream = imap_timeout("IMAP LIST", session.list(None, Some("*")))
        .await?
        .map_err(|e| map_imap_command_error(e, "IMAP LIST"))?
        .try_collect();
    let names: Vec<_> = imap_timeout("IMAP LIST read", names_stream)
        .await?
        .map_err(|e| map_imap_command_error(e, "IMAP LIST read"))?;

    let mut out = Vec::with_capacity(names.len());
    for name in names {
        let path = name.name().to_string();
        let delimiter = name.delimiter().map(|d| d.to_string());
        let attributes: Vec<String> = name.attributes().iter().map(|a| format!("{a:?}")).collect();
        let selectable = !attributes
            .iter()
            .any(|a| a.eq_ignore_ascii_case("NoSelect"));
        let parent_path = parent_path(&path, delimiter.as_deref());
        out.push(RemoteMailbox {
            path: path.clone(),
            name: display_name(&path, delimiter.as_deref()),
            delimiter,
            parent_path,
            attributes,
            selectable,
        });
    }

    let _ = session.logout().await;
    Ok(out)
}

async fn fetch_next_imap_message_summaries<T>(
    client: Client<T>,
    settings: &MailServerConfig,
    password: &str,
    folder_path: &str,
    previous_uid_validity: Option<u32>,
    lowest_synced_uid: Option<u32>,
    highest_synced_uid: Option<u32>,
    limit: u32,
) -> Result<RemoteMailboxSync>
where
    T: AsyncRead + AsyncWrite + Unpin + fmt::Debug + Send,
{
    let limit = limit.max(1);
    let mut session = login_imap_client(client, settings, password).await?;
    let mailbox = imap_timeout("IMAP EXAMINE", session.examine(folder_path))
        .await?
        .map_err(|e| map_imap_command_error(e, "IMAP EXAMINE"))?;
    if mailbox.exists > 0 && (mailbox.uid_next.is_none() || mailbox.uid_validity.is_none()) {
        let _ = session.logout().await;
        return Err(AppError::Internal(
            "IMAP mailbox does not expose UIDNEXT/UIDVALIDITY for safe sync".into(),
        ));
    }

    let uid_validity_changed =
        previous_uid_validity.is_some() && mailbox.uid_validity != previous_uid_validity;
    let effective_lowest = if uid_validity_changed {
        None
    } else {
        lowest_synced_uid
    };
    let effective_highest = if uid_validity_changed {
        None
    } else {
        highest_synced_uid
    };

    if mailbox.exists == 0 {
        let _ = session.logout().await;
        return Ok(RemoteMailboxSync {
            status: RemoteMailboxStatus {
                uid_validity: mailbox.uid_validity,
                uid_next: mailbox.uid_next,
                exists: Some(mailbox.exists),
                unseen: mailbox.unseen,
            },
            uid_validity_changed,
            synced_uid_ranges: Vec::new(),
            lowest_synced_uid: None,
            highest_synced_uid: None,
            completed: true,
            messages: Vec::new(),
        });
    }

    let plan = next_uid_sync_plan(effective_lowest, effective_highest, mailbox.uid_next, limit);
    let fetch_plans = sync_fetch_plans(plan, effective_lowest, effective_highest, limit);

    let messages = if fetch_plans.is_empty() {
        Vec::new()
    } else {
        let uid_set = fetch_plans
            .iter()
            .map(|plan| format!("{}:{}", plan.start, plan.end))
            .collect::<Vec<_>>()
            .join(",");
        let fetch_stream = imap_timeout(
            "IMAP UID FETCH",
            session.uid_fetch(
                uid_set,
                "(UID FLAGS INTERNALDATE RFC822.SIZE ENVELOPE BODYSTRUCTURE)",
            ),
        )
        .await?
        .map_err(|e| map_imap_command_error(e, "IMAP UID FETCH"))?
        .try_collect();
        let fetches: Vec<_> = imap_timeout("IMAP UID FETCH read", fetch_stream)
            .await?
            .map_err(|e| map_imap_command_error(e, "IMAP UID FETCH read"))?;
        fetches.iter().filter_map(remote_message_summary).collect()
    };

    let _ = session.logout().await;
    let synced_uid_ranges = fetch_plans
        .iter()
        .map(|plan| RemoteUidRange {
            start: plan.start,
            end: plan.end,
        })
        .collect();
    let (lowest_synced_uid, highest_synced_uid) =
        updated_uid_cursors(effective_lowest, effective_highest, plan);
    let completed = sync_completed(lowest_synced_uid, highest_synced_uid, mailbox.uid_next);

    Ok(RemoteMailboxSync {
        status: RemoteMailboxStatus {
            uid_validity: mailbox.uid_validity,
            uid_next: mailbox.uid_next,
            exists: Some(mailbox.exists),
            unseen: mailbox.unseen,
        },
        uid_validity_changed,
        synced_uid_ranges,
        lowest_synced_uid,
        highest_synced_uid,
        completed,
        messages,
    })
}

async fn fetch_imap_message_body<T>(
    client: Client<T>,
    settings: &MailServerConfig,
    password: &str,
    folder_path: &str,
    uid: u32,
) -> Result<RemoteMessageBody>
where
    T: AsyncRead + AsyncWrite + Unpin + fmt::Debug + Send,
{
    let mut session = login_imap_client(client, settings, password).await?;
    imap_timeout("IMAP EXAMINE", session.examine(folder_path))
        .await?
        .map_err(|e| map_imap_command_error(e, "IMAP EXAMINE"))?;

    let fetch_stream = imap_timeout(
        "IMAP UID FETCH body",
        session.uid_fetch(uid.to_string(), "(UID BODY.PEEK[])"),
    )
    .await?
    .map_err(|e| map_imap_command_error(e, "IMAP UID FETCH body"))?
    .try_collect();
    let fetches: Vec<_> = imap_timeout("IMAP UID FETCH body read", fetch_stream)
        .await?
        .map_err(|e| map_imap_command_error(e, "IMAP UID FETCH body read"))?;
    let body = fetches
        .iter()
        .find_map(|fetch| fetch.body().map(|body| body.to_vec()))
        .ok_or_else(|| AppError::NotFound("Mail message body".into()))?;
    let _ = session.logout().await;
    Ok(parse_message_body(&body))
}

async fn set_imap_message_flag<T>(
    client: Client<T>,
    settings: &MailServerConfig,
    password: &str,
    folder_path: &str,
    uid: u32,
    flag: RemoteMessageFlag,
    enabled: bool,
) -> Result<Vec<String>>
where
    T: AsyncRead + AsyncWrite + Unpin + fmt::Debug + Send,
{
    let mut session = login_imap_client(client, settings, password).await?;
    imap_timeout("IMAP SELECT", session.select(folder_path))
        .await?
        .map_err(|e| map_imap_command_error(e, "IMAP SELECT"))?;

    {
        let query = flag_store_query(flag, enabled);
        let updates_stream =
            imap_timeout("IMAP UID STORE", session.uid_store(uid.to_string(), query))
                .await?
                .map_err(|e| map_imap_command_error(e, "IMAP UID STORE"))?
                .try_collect();
        let _updates: Vec<_> = imap_timeout("IMAP UID STORE read", updates_stream)
            .await?
            .map_err(|e| map_imap_command_error(e, "IMAP UID STORE read"))?;
    }

    let flags = fetch_imap_message_flags(&mut session, uid).await?;
    let _ = session.logout().await;
    Ok(flags)
}

async fn set_imap_messages_flag<T>(
    client: Client<T>,
    settings: &MailServerConfig,
    password: &str,
    folder_path: &str,
    uids: &[u32],
    flag: RemoteMessageFlag,
    enabled: bool,
) -> Result<Vec<RemoteMessageFlags>>
where
    T: AsyncRead + AsyncWrite + Unpin + fmt::Debug + Send,
{
    let Some(uid_set) = imap_uid_set(uids) else {
        return Ok(Vec::new());
    };
    let mut session = login_imap_client(client, settings, password).await?;
    imap_timeout("IMAP SELECT", session.select(folder_path))
        .await?
        .map_err(|e| map_imap_command_error(e, "IMAP SELECT"))?;

    {
        let query = flag_store_query(flag, enabled);
        let updates_stream =
            imap_timeout("IMAP UID STORE", session.uid_store(uid_set.clone(), query))
                .await?
                .map_err(|e| map_imap_command_error(e, "IMAP UID STORE"))?
                .try_collect();
        let _updates: Vec<_> = imap_timeout("IMAP UID STORE read", updates_stream)
            .await?
            .map_err(|e| map_imap_command_error(e, "IMAP UID STORE read"))?;
    }

    let flags = fetch_imap_messages_flags(&mut session, &uid_set).await?;
    let _ = session.logout().await;
    Ok(flags)
}

async fn mark_imap_folder_read<T>(
    client: Client<T>,
    settings: &MailServerConfig,
    password: &str,
    folder_path: &str,
) -> Result<()>
where
    T: AsyncRead + AsyncWrite + Unpin + fmt::Debug + Send,
{
    let mut session = login_imap_client(client, settings, password).await?;
    let mailbox = imap_timeout("IMAP SELECT", session.select(folder_path))
        .await?
        .map_err(|e| map_imap_command_error(e, "IMAP SELECT"))?;
    if mailbox.exists == 0 {
        let _ = session.logout().await;
        return Ok(());
    }

    let updates_stream = imap_timeout(
        "IMAP UID STORE mark folder read",
        session.uid_store("1:*".to_string(), "+FLAGS.SILENT (\\Seen)"),
    )
    .await?
    .map_err(|e| map_imap_command_error(e, "IMAP UID STORE mark folder read"))?
    .try_collect();
    let _updates: Vec<_> = imap_timeout("IMAP UID STORE mark folder read output", updates_stream)
        .await?
        .map_err(|e| map_imap_command_error(e, "IMAP UID STORE mark folder read output"))?;
    let _ = session.logout().await;
    Ok(())
}

async fn move_imap_message<T>(
    client: Client<T>,
    settings: &MailServerConfig,
    password: &str,
    source_folder_path: &str,
    uid: u32,
    destination_folder_path: &str,
) -> Result<()>
where
    T: AsyncRead + AsyncWrite + Unpin + fmt::Debug + Send,
{
    let mut session = login_imap_client(client, settings, password).await?;
    let capabilities = imap_timeout("IMAP CAPABILITY", session.capabilities())
        .await?
        .map_err(|e| map_imap_command_error(e, "IMAP CAPABILITY"))?;
    if !capabilities.has_str("MOVE") {
        let _ = session.logout().await;
        return Err(AppError::BadRequest(mail_move_unsupported_message()));
    }

    imap_timeout("IMAP SELECT", session.select(source_folder_path))
        .await?
        .map_err(|e| map_imap_command_error(e, "IMAP SELECT"))?;
    imap_timeout(
        "IMAP UID MOVE",
        session.uid_mv(uid.to_string(), destination_folder_path),
    )
    .await?
    .map_err(|e| map_imap_command_error(e, "IMAP UID MOVE"))?;
    let _ = session.logout().await;
    Ok(())
}

async fn move_imap_messages<T>(
    client: Client<T>,
    settings: &MailServerConfig,
    password: &str,
    source_folder_path: &str,
    uids: &[u32],
    destination_folder_path: &str,
) -> Result<()>
where
    T: AsyncRead + AsyncWrite + Unpin + fmt::Debug + Send,
{
    let Some(uid_set) = imap_uid_set(uids) else {
        return Ok(());
    };
    let mut session = login_imap_client(client, settings, password).await?;
    let capabilities = imap_timeout("IMAP CAPABILITY", session.capabilities())
        .await?
        .map_err(|e| map_imap_command_error(e, "IMAP CAPABILITY"))?;
    if !capabilities.has_str("MOVE") {
        let _ = session.logout().await;
        return Err(AppError::BadRequest(mail_move_unsupported_message()));
    }

    imap_timeout("IMAP SELECT", session.select(source_folder_path))
        .await?
        .map_err(|e| map_imap_command_error(e, "IMAP SELECT"))?;
    imap_timeout(
        "IMAP UID MOVE",
        session.uid_mv(uid_set, destination_folder_path),
    )
    .await?
    .map_err(|e| map_imap_command_error(e, "IMAP UID MOVE"))?;
    let _ = session.logout().await;
    Ok(())
}

async fn fetch_imap_message_flags<T>(session: &mut Session<T>, uid: u32) -> Result<Vec<String>>
where
    T: AsyncRead + AsyncWrite + Unpin + fmt::Debug + Send,
{
    let fetch_stream = imap_timeout(
        "IMAP UID FETCH flags",
        session.uid_fetch(uid.to_string(), "(UID FLAGS)"),
    )
    .await?
    .map_err(|e| map_imap_command_error(e, "IMAP UID FETCH flags"))?
    .try_collect();
    let fetches: Vec<_> = imap_timeout("IMAP UID FETCH flags read", fetch_stream)
        .await?
        .map_err(|e| map_imap_command_error(e, "IMAP UID FETCH flags read"))?;
    fetches
        .iter()
        .find(|fetch| fetch.uid == Some(uid))
        .map(|fetch| fetch.flags().map(flag_name).collect())
        .ok_or_else(|| AppError::NotFound("Mail message".into()))
}

async fn fetch_imap_messages_flags<T>(
    session: &mut Session<T>,
    uid_set: &str,
) -> Result<Vec<RemoteMessageFlags>>
where
    T: AsyncRead + AsyncWrite + Unpin + fmt::Debug + Send,
{
    let fetch_stream = imap_timeout(
        "IMAP UID FETCH flags",
        session.uid_fetch(uid_set.to_string(), "(UID FLAGS)"),
    )
    .await?
    .map_err(|e| map_imap_command_error(e, "IMAP UID FETCH flags"))?
    .try_collect();
    let fetches: Vec<_> = imap_timeout("IMAP UID FETCH flags read", fetch_stream)
        .await?
        .map_err(|e| map_imap_command_error(e, "IMAP UID FETCH flags read"))?;
    Ok(fetches
        .iter()
        .filter_map(|fetch| {
            Some(RemoteMessageFlags {
                uid: fetch.uid?,
                flags: fetch.flags().map(flag_name).collect(),
            })
        })
        .collect())
}

fn imap_uid_set(uids: &[u32]) -> Option<String> {
    let mut uids = uids.to_vec();
    uids.sort_unstable();
    uids.dedup();
    if uids.is_empty() {
        None
    } else {
        Some(
            uids.iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(","),
        )
    }
}

async fn imap_message_exists_by_message_id<T>(
    client: Client<T>,
    settings: &MailServerConfig,
    password: &str,
    folder_path: &str,
    message_id: &str,
) -> Result<bool>
where
    T: AsyncRead + AsyncWrite + Unpin + fmt::Debug + Send,
{
    let mut session = login_imap_client(client, settings, password).await?;
    imap_timeout("IMAP EXAMINE", session.examine(folder_path))
        .await?
        .map_err(|e| map_imap_command_error(e, "IMAP EXAMINE"))?;
    let query = format!(
        "HEADER Message-ID {}",
        quoted_imap_search_string(message_id)?
    );
    let uids = imap_timeout("IMAP UID SEARCH", session.uid_search(query))
        .await?
        .map_err(|e| map_imap_command_error(e, "IMAP UID SEARCH"))?;
    let _ = session.logout().await;
    Ok(!uids.is_empty())
}

async fn append_imap_message<T>(
    client: Client<T>,
    settings: &MailServerConfig,
    password: &str,
    folder_path: &str,
    raw_message: &[u8],
) -> Result<()>
where
    T: AsyncRead + AsyncWrite + Unpin + fmt::Debug + Send,
{
    let mut session = login_imap_client(client, settings, password).await?;
    imap_timeout(
        "IMAP APPEND",
        session.append(folder_path, Some("(\\Seen)"), None, raw_message),
    )
    .await?
    .map_err(|e| map_imap_command_error(e, "IMAP APPEND"))?;
    let _ = session.logout().await;
    Ok(())
}

fn smtp_tls_parameters(settings: &MailServerConfig) -> Result<TlsParameters> {
    TlsParameters::new(settings.host.clone())
        .map_err(|e| AppError::Internal(format!("SMTP TLS configuration failed: {e}")))
}

fn map_smtp_error(err: lettre::transport::smtp::Error, operation: &str) -> AppError {
    if err.is_client() || err.is_response() || err.is_permanent() {
        AppError::BadRequest(format!("{operation} failed: {err}"))
    } else {
        AppError::ExternalService(format!("{operation} failed with the mail provider: {err}"))
    }
}

fn mail_move_unsupported_message() -> String {
    "IMAP server does not advertise MOVE; move, archive, and trash actions are not supported for \
     this account yet"
        .to_string()
}

fn build_smtp_message(message: RemoteOutgoingMessage) -> Result<Message> {
    let mut builder = Message::builder()
        .message_id(Some(message.message_id.clone()))
        .from(mailbox_from_address(&message.from)?)
        .subject(message.subject);

    if let Some(reply_to) = message.reply_to {
        builder = builder.reply_to(mailbox_from_address(&reply_to)?);
    }
    for recipient in message.to {
        builder = builder.to(mailbox_from_address(&recipient)?);
    }
    for recipient in message.cc {
        builder = builder.cc(mailbox_from_address(&recipient)?);
    }
    for recipient in message.bcc {
        builder = builder.bcc(mailbox_from_address(&recipient)?);
    }
    if let Some(in_reply_to) = clean_message_header_value(message.in_reply_to.as_deref())? {
        builder = builder.raw_header(HeaderValue::new(
            HeaderName::new_from_ascii_str("In-Reply-To"),
            in_reply_to,
        ));
    }
    let references = clean_references_header_value(&message.references)?;
    if let Some(references) = references {
        builder = builder.raw_header(HeaderValue::new(
            HeaderName::new_from_ascii_str("References"),
            references,
        ));
    }

    let body_html = message
        .body_html
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());

    let attachments = message.attachments;
    if attachments.is_empty() {
        return match body_html {
            Some(body_html) => builder
                .multipart(MultiPart::alternative_plain_html(
                    message.body_text,
                    body_html,
                ))
                .map_err(|e| AppError::BadRequest(format!("mail message could not be built: {e}"))),
            None => builder
                .body(message.body_text)
                .map_err(|e| AppError::BadRequest(format!("mail message could not be built: {e}"))),
        };
    }

    let mut mixed = match body_html {
        Some(body_html) => MultiPart::mixed().multipart(MultiPart::alternative_plain_html(
            message.body_text,
            body_html,
        )),
        None => MultiPart::mixed().singlepart(SinglePart::plain(message.body_text)),
    };
    for attachment in attachments {
        mixed = mixed.singlepart(Attachment::new(attachment.filename).body(
            attachment.data,
            outgoing_attachment_content_type(&attachment.content_type),
        ));
    }
    builder
        .multipart(mixed)
        .map_err(|e| AppError::BadRequest(format!("mail message could not be built: {e}")))
}

fn outgoing_attachment_content_type(value: &str) -> ContentType {
    ContentType::parse(value)
        .unwrap_or_else(|_| ContentType::parse("application/octet-stream").unwrap())
}

fn clean_message_header_value(value: Option<&str>) -> Result<Option<String>> {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    if value.contains('\r') || value.contains('\n') {
        return Err(AppError::BadRequest(
            "mail message header values cannot contain line breaks".into(),
        ));
    }
    Ok(Some(value.to_string()))
}

fn clean_references_header_value(values: &[String]) -> Result<Option<String>> {
    let mut out = Vec::new();
    for value in values {
        if let Some(value) = clean_message_header_value(Some(value))? {
            out.push(value);
        }
    }
    if out.is_empty() {
        Ok(None)
    } else {
        Ok(Some(out.join(" ")))
    }
}

fn mailbox_from_address(address: &RemoteMailAddress) -> Result<Mailbox> {
    if address.name.as_deref().is_none_or(str::is_empty) {
        if let Ok(mailbox) = address.address.parse::<Mailbox>() {
            return Ok(mailbox);
        }
    }
    let email = address
        .address
        .parse()
        .map_err(|e| AppError::BadRequest(format!("invalid email address: {e}")))?;
    Ok(Mailbox::new(
        address.name.as_ref().map(|value| value.trim().to_string()),
        email,
    ))
}

fn smtp_response_text(response: &Response) -> Option<String> {
    response
        .first_line()
        .map(str::to_string)
        .or_else(|| response.message().next().map(str::to_string))
}

fn quoted_imap_search_string(value: &str) -> Result<String> {
    if value.contains('\r') || value.contains('\n') {
        return Err(AppError::BadRequest(
            "mail search value cannot contain line breaks".into(),
        ));
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        if ch == '"' || ch == '\\' {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    Ok(out)
}

fn capability_name(cap: &Capability) -> String {
    match cap {
        Capability::Imap4rev1 => "IMAP4rev1".to_string(),
        Capability::Auth(value) => format!("AUTH={value}"),
        Capability::Atom(value) => value.clone(),
    }
}

#[derive(Debug, Clone)]
pub struct RemoteMailbox {
    pub path: String,
    pub name: String,
    pub delimiter: Option<String>,
    pub parent_path: Option<String>,
    pub attributes: Vec<String>,
    pub selectable: bool,
}

#[derive(Debug, Clone)]
pub struct RemoteMailboxStatus {
    pub uid_validity: Option<u32>,
    pub uid_next: Option<u32>,
    pub exists: Option<u32>,
    pub unseen: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct RemoteMailboxSync {
    pub status: RemoteMailboxStatus,
    pub uid_validity_changed: bool,
    pub synced_uid_ranges: Vec<RemoteUidRange>,
    pub lowest_synced_uid: Option<u32>,
    pub highest_synced_uid: Option<u32>,
    pub completed: bool,
    pub messages: Vec<RemoteMessageSummary>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteUidRange {
    pub start: u32,
    pub end: u32,
}

#[derive(Debug, Clone)]
pub struct RemoteMailAddress {
    pub name: Option<String>,
    pub address: String,
}

#[derive(Debug, Clone)]
pub struct RemoteOutgoingMessage {
    pub message_id: String,
    pub from: RemoteMailAddress,
    pub reply_to: Option<RemoteMailAddress>,
    pub to: Vec<RemoteMailAddress>,
    pub cc: Vec<RemoteMailAddress>,
    pub bcc: Vec<RemoteMailAddress>,
    pub subject: String,
    pub body_text: String,
    pub body_html: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub attachments: Vec<RemoteOutgoingAttachment>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteOutgoingAttachment {
    pub filename: String,
    pub content_type: String,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteSendResult {
    pub message_id: String,
    pub response: Option<String>,
    pub raw_message: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct RemoteMessageSummary {
    pub uid: u32,
    pub message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub subject: Option<String>,
    pub from: Vec<RemoteMailAddress>,
    pub to: Vec<RemoteMailAddress>,
    pub cc: Vec<RemoteMailAddress>,
    pub bcc: Vec<RemoteMailAddress>,
    pub date: Option<DateTime<Utc>>,
    pub internal_date: Option<DateTime<Utc>>,
    pub flags: Vec<String>,
    pub size_bytes: Option<u64>,
    pub has_attachments: bool,
}

#[derive(Debug, Clone)]
pub struct RemoteMessageFlags {
    pub uid: u32,
    pub flags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteMessageBody {
    pub raw: Vec<u8>,
    pub text: Option<String>,
    pub html: Option<String>,
    pub attachments: Vec<RemoteAttachment>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteAttachment {
    pub filename: Option<String>,
    pub content_type: Option<String>,
    pub content_id: Option<String>,
    pub disposition: Option<String>,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteMessageFlag {
    Seen,
    Flagged,
}

fn flag_store_query(flag: RemoteMessageFlag, enabled: bool) -> &'static str {
    match (flag, enabled) {
        (RemoteMessageFlag::Seen, true) => "+FLAGS.SILENT (\\Seen)",
        (RemoteMessageFlag::Seen, false) => "-FLAGS.SILENT (\\Seen)",
        (RemoteMessageFlag::Flagged, true) => "+FLAGS.SILENT (\\Flagged)",
        (RemoteMessageFlag::Flagged, false) => "-FLAGS.SILENT (\\Flagged)",
    }
}

fn display_name(path: &str, delimiter: Option<&str>) -> String {
    let leaf = delimiter
        .and_then(|d| path.rsplit(d).next())
        .filter(|s| !s.is_empty())
        .unwrap_or(path);
    decode_imap_utf7(leaf)
}

/// Decode every segment of an IMAP mailbox path from modified UTF-7 for
/// display, leaving the hierarchy delimiter untouched. The result is for the UI
/// only; the raw `path` remains the identifier used for IMAP commands.
pub(crate) fn decode_imap_utf7_path(path: &str, delimiter: Option<&str>) -> String {
    match delimiter {
        Some(d) if !d.is_empty() => path
            .split(d)
            .map(decode_imap_utf7)
            .collect::<Vec<_>>()
            .join(d),
        _ => decode_imap_utf7(path),
    }
}

/// Decode an IMAP mailbox name from modified UTF-7 (RFC 3501 §5.1.3) into its
/// Unicode form for display. The wire form encodes non-ASCII via `&...-` shift
/// sequences (e.g. `&BCEEPwQwBDw-` -> `Спам`); ASCII passes through unchanged
/// and `&-` is a literal `&`. A malformed sequence is preserved verbatim so no
/// information is silently lost. Folder paths are NOT decoded — they remain the
/// IMAP wire identifier used for SELECT/EXAMINE.
fn decode_imap_utf7(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'&' {
            out.push(bytes[i] as char);
            i += 1;
            continue;
        }
        let start = i + 1;
        let mut j = start;
        while j < bytes.len() && bytes[j] != b'-' {
            j += 1;
        }
        let chunk = &input[start..j];
        if chunk.is_empty() {
            out.push('&');
        } else if let Some(decoded) = decode_modified_base64_utf16(chunk) {
            out.push_str(&decoded);
        } else {
            out.push('&');
            out.push_str(chunk);
            if j < bytes.len() {
                out.push('-');
            }
        }
        i = j + 1;
    }
    out
}

fn decode_modified_base64_utf16(chunk: &str) -> Option<String> {
    let standard: String = chunk
        .chars()
        .map(|c| if c == ',' { '/' } else { c })
        .collect();
    let raw = base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(standard.as_bytes())
        .ok()?;
    if raw.len() % 2 != 0 {
        return None;
    }
    let units: Vec<u16> = raw
        .chunks_exact(2)
        .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
        .collect();
    String::from_utf16(&units).ok()
}

fn parent_path(path: &str, delimiter: Option<&str>) -> Option<String> {
    let delimiter = delimiter?;
    let (parent, _) = path.rsplit_once(delimiter)?;
    if parent.is_empty() {
        None
    } else {
        Some(parent.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UidSyncPlan {
    start: u32,
    end: u32,
    direction: UidSyncDirection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UidSyncDirection {
    Latest,
    Newer,
    Older,
    Refresh,
}

fn next_uid_sync_plan(
    lowest_synced_uid: Option<u32>,
    highest_synced_uid: Option<u32>,
    uid_next: Option<u32>,
    limit: u32,
) -> Option<UidSyncPlan> {
    let limit = limit.max(1);
    let uid_next = uid_next?;
    let last_available = uid_next.checked_sub(1)?;
    if last_available == 0 {
        return None;
    }

    if lowest_synced_uid.is_none() || highest_synced_uid.is_none() {
        let end = last_available;
        let start = end.saturating_sub(limit.saturating_sub(1)).max(1);
        return Some(UidSyncPlan {
            start,
            end,
            direction: UidSyncDirection::Latest,
        });
    }

    if let Some(highest) = highest_synced_uid {
        if highest < last_available {
            let start = highest.saturating_add(1);
            let end = start
                .saturating_add(limit.saturating_sub(1))
                .min(last_available);
            return Some(UidSyncPlan {
                start,
                end,
                direction: UidSyncDirection::Newer,
            });
        }
    }

    let lowest = lowest_synced_uid?;
    if lowest <= 1 {
        let end = last_available;
        let start = end.saturating_sub(limit.saturating_sub(1)).max(1);
        return Some(UidSyncPlan {
            start,
            end,
            direction: UidSyncDirection::Refresh,
        });
    }
    let end = lowest.saturating_sub(1);
    let start = end.saturating_sub(limit.saturating_sub(1)).max(1);
    Some(UidSyncPlan {
        start,
        end,
        direction: UidSyncDirection::Older,
    })
}

fn latest_cached_refresh_plan(
    lowest_synced_uid: Option<u32>,
    highest_synced_uid: Option<u32>,
    limit: u32,
) -> Option<UidSyncPlan> {
    let limit = limit.max(1);
    let lowest = lowest_synced_uid?;
    let highest = highest_synced_uid?;
    if lowest > highest {
        return None;
    }

    let end = highest;
    let start = end.saturating_sub(limit.saturating_sub(1)).max(lowest);
    Some(UidSyncPlan {
        start,
        end,
        direction: UidSyncDirection::Refresh,
    })
}

fn sync_fetch_plans(
    primary: Option<UidSyncPlan>,
    lowest_synced_uid: Option<u32>,
    highest_synced_uid: Option<u32>,
    limit: u32,
) -> Vec<UidSyncPlan> {
    let mut plans = primary.into_iter().collect::<Vec<_>>();
    let refresh_needed = primary
        .map(|plan| {
            !matches!(
                plan.direction,
                UidSyncDirection::Latest | UidSyncDirection::Refresh
            )
        })
        .unwrap_or(false);
    if refresh_needed {
        if let Some(refresh) =
            latest_cached_refresh_plan(lowest_synced_uid, highest_synced_uid, limit)
        {
            if !plans
                .iter()
                .any(|plan| plan.start == refresh.start && plan.end == refresh.end)
            {
                plans.push(refresh);
            }
        }
    }
    plans
}

fn updated_uid_cursors(
    current_lowest: Option<u32>,
    current_highest: Option<u32>,
    plan: Option<UidSyncPlan>,
) -> (Option<u32>, Option<u32>) {
    let Some(plan) = plan else {
        return (current_lowest, current_highest);
    };

    match plan.direction {
        UidSyncDirection::Latest => (Some(plan.start), Some(plan.end)),
        UidSyncDirection::Newer => (current_lowest, Some(plan.end)),
        UidSyncDirection::Older => (Some(plan.start), current_highest),
        UidSyncDirection::Refresh => (current_lowest, current_highest),
    }
}

fn sync_completed(
    lowest_synced_uid: Option<u32>,
    highest_synced_uid: Option<u32>,
    uid_next: Option<u32>,
) -> bool {
    let Some(uid_next) = uid_next else {
        return true;
    };
    let Some(last_available) = uid_next.checked_sub(1) else {
        return true;
    };
    let Some(lowest) = lowest_synced_uid else {
        return false;
    };
    let Some(highest) = highest_synced_uid else {
        return false;
    };
    lowest <= 1 && highest >= last_available
}

fn remote_message_summary(fetch: &async_imap::types::Fetch) -> Option<RemoteMessageSummary> {
    let uid = fetch.uid?;
    let envelope = fetch.envelope();
    Some(RemoteMessageSummary {
        uid,
        message_id: envelope
            .and_then(|e| e.message_id.as_deref())
            .and_then(decode_bytes),
        in_reply_to: envelope
            .and_then(|e| e.in_reply_to.as_deref())
            .and_then(decode_bytes),
        subject: envelope
            .and_then(|e| e.subject.as_deref())
            .and_then(decode_mail_header_bytes),
        from: envelope
            .and_then(|e| e.from.as_ref())
            .map(|addresses| {
                addresses
                    .iter()
                    .filter_map(|address| {
                        let mailbox = address.mailbox.as_deref().and_then(decode_bytes)?;
                        let host = address.host.as_deref().and_then(decode_bytes)?;
                        Some(RemoteMailAddress {
                            name: address.name.as_deref().and_then(decode_mail_header_bytes),
                            address: format!("{mailbox}@{host}"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default(),
        to: envelope
            .and_then(|e| e.to.as_ref())
            .map(|addresses| {
                addresses
                    .iter()
                    .filter_map(|address| {
                        let mailbox = address.mailbox.as_deref().and_then(decode_bytes)?;
                        let host = address.host.as_deref().and_then(decode_bytes)?;
                        Some(RemoteMailAddress {
                            name: address.name.as_deref().and_then(decode_mail_header_bytes),
                            address: format!("{mailbox}@{host}"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default(),
        cc: envelope
            .and_then(|e| e.cc.as_ref())
            .map(|addresses| {
                addresses
                    .iter()
                    .filter_map(|address| {
                        let mailbox = address.mailbox.as_deref().and_then(decode_bytes)?;
                        let host = address.host.as_deref().and_then(decode_bytes)?;
                        Some(RemoteMailAddress {
                            name: address.name.as_deref().and_then(decode_mail_header_bytes),
                            address: format!("{mailbox}@{host}"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default(),
        bcc: envelope
            .and_then(|e| e.bcc.as_ref())
            .map(|addresses| {
                addresses
                    .iter()
                    .filter_map(|address| {
                        let mailbox = address.mailbox.as_deref().and_then(decode_bytes)?;
                        let host = address.host.as_deref().and_then(decode_bytes)?;
                        Some(RemoteMailAddress {
                            name: address.name.as_deref().and_then(decode_mail_header_bytes),
                            address: format!("{mailbox}@{host}"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default(),
        date: envelope
            .and_then(|e| e.date.as_deref())
            .and_then(parse_envelope_date),
        internal_date: fetch.internal_date().map(|dt| dt.with_timezone(&Utc)),
        flags: fetch.flags().map(flag_name).collect(),
        size_bytes: fetch.size.map(u64::from),
        has_attachments: fetch
            .bodystructure()
            .map(bodystructure_has_attachment)
            .unwrap_or(false),
    })
}

fn bodystructure_has_attachment(structure: &BodyStructure<'_>) -> bool {
    match structure {
        BodyStructure::Basic { common, .. } | BodyStructure::Text { common, .. } => {
            body_common_has_attachment(common)
        }
        BodyStructure::Message { common, body, .. } => {
            body_common_has_attachment(common) || bodystructure_has_attachment(body)
        }
        BodyStructure::Multipart { bodies, .. } => bodies.iter().any(bodystructure_has_attachment),
    }
}

fn body_common_has_attachment(common: &BodyContentCommon<'_>) -> bool {
    let disposition_has_attachment = common
        .disposition
        .as_ref()
        .map(|disposition| {
            disposition.ty.eq_ignore_ascii_case("attachment")
                || body_params_has_key(&disposition.params, "filename")
        })
        .unwrap_or(false);
    disposition_has_attachment || body_params_has_key(&common.ty.params, "name")
}

fn body_params_has_key(params: &BodyParams<'_>, key: &str) -> bool {
    params
        .as_ref()
        .map(|params| {
            params
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case(key))
        })
        .unwrap_or(false)
}

fn decode_bytes(bytes: &[u8]) -> Option<String> {
    let value = String::from_utf8_lossy(bytes).trim().to_string();
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

pub fn decode_mail_header_text(value: &str) -> String {
    decode_mail_header_bytes(value.as_bytes()).unwrap_or_else(|| value.trim().to_string())
}

fn decode_mail_header_bytes(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }

    let mut raw = Vec::with_capacity(bytes.len() + "Subject: \r\n\r\n".len());
    raw.extend_from_slice(b"Subject: ");
    for byte in bytes {
        raw.push(match *byte {
            b'\r' | b'\n' => b' ',
            value => value,
        });
    }
    raw.extend_from_slice(b"\r\n\r\n");

    MessageParser::default()
        .parse(&raw)
        .and_then(|message| message.subject().map(str::trim).map(str::to_string))
        .filter(|value| !value.is_empty())
        .or_else(|| decode_bytes(bytes))
}

fn parse_envelope_date(bytes: &[u8]) -> Option<DateTime<Utc>> {
    let value = String::from_utf8_lossy(bytes);
    DateTime::parse_from_rfc2822(value.trim())
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn flag_name(flag: Flag<'_>) -> String {
    match flag {
        Flag::Seen => "\\Seen".to_string(),
        Flag::Answered => "\\Answered".to_string(),
        Flag::Flagged => "\\Flagged".to_string(),
        Flag::Deleted => "\\Deleted".to_string(),
        Flag::Draft => "\\Draft".to_string(),
        Flag::Recent => "\\Recent".to_string(),
        Flag::MayCreate => "\\*".to_string(),
        Flag::Custom(value) => value.to_string(),
    }
}

fn parse_message_body(raw: &[u8]) -> RemoteMessageBody {
    let Some(message) = MessageParser::default().parse(raw) else {
        return RemoteMessageBody {
            raw: raw.to_vec(),
            text: Some(raw_message_to_plain_text_fallback(raw)),
            html: None,
            attachments: Vec::new(),
        };
    };

    let text = message
        .body_text(0)
        .map(|body| body.into_owned())
        .map(|body| normalize_plain_text(&body))
        .filter(|body| !body.is_empty());
    let html = message
        .body_html(0)
        .map(|body| body.into_owned())
        .map(|body| sanitize_message_html(&body))
        .filter(|body| !body.trim().is_empty());

    if text.is_some() || html.is_some() {
        RemoteMessageBody {
            raw: raw.to_vec(),
            text,
            html,
            attachments: extract_message_attachments(&message),
        }
    } else {
        RemoteMessageBody {
            raw: raw.to_vec(),
            text: Some(raw_message_to_plain_text_fallback(raw)),
            html: None,
            attachments: extract_message_attachments(&message),
        }
    }
}

fn extract_message_attachments(message: &mail_parser::Message<'_>) -> Vec<RemoteAttachment> {
    message
        .attachments()
        .filter_map(|part| {
            let data = match &part.body {
                PartType::Binary(bytes) | PartType::InlineBinary(bytes) => bytes.as_ref().to_vec(),
                PartType::Text(text) | PartType::Html(text) => text.as_bytes().to_vec(),
                PartType::Message(message) => message.raw_message.as_ref().to_vec(),
                PartType::Multipart(_) => return None,
            };
            Some(RemoteAttachment {
                filename: part.attachment_name().map(str::to_string),
                content_type: part.content_type().map(content_type_label),
                content_id: part.content_id().map(str::to_string),
                disposition: part
                    .content_disposition()
                    .map(|disposition| disposition.ctype().to_string()),
                data,
            })
        })
        .collect()
}

fn content_type_label(content_type: &mail_parser::ContentType<'_>) -> String {
    match content_type.subtype() {
        Some(subtype) => format!("{}/{}", content_type.ctype(), subtype),
        None => content_type.ctype().to_string(),
    }
}

fn sanitize_message_html(input: &str) -> String {
    let mut builder = ammonia::Builder::default();
    builder.url_relative(ammonia::UrlRelative::Deny);
    builder.add_url_schemes(&["cid"]);
    builder.attribute_filter(|element, attribute, value| match (element, attribute) {
        ("img", "src") if is_mail_image_src_allowed(value) => Some(value.into()),
        ("img", "src") | ("img", "srcset") | ("source", "src") | ("source", "srcset") => None,
        _ => Some(value.into()),
    });
    block_remote_mail_image_sources(&builder.clean(input).to_string())
}

fn is_mail_image_src_allowed(value: &str) -> bool {
    let value = value.trim();
    value
        .get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("cid:"))
        || url::Url::parse(value)
            .ok()
            .is_some_and(|url| matches!(url.scheme(), "http" | "https"))
}

fn is_remote_mail_image_src(value: &str) -> bool {
    url::Url::parse(value.trim())
        .ok()
        .is_some_and(|url| matches!(url.scheme(), "http" | "https"))
}

fn block_remote_mail_image_sources(html: &str) -> String {
    let document = kuchikiki::parse_html().one(html).document_node;
    let Ok(body) = document.select_first("body") else {
        return html.to_string();
    };
    let Ok(images) = body.as_node().select("img") else {
        return html.to_string();
    };

    let mut changed = false;
    for image in images {
        let src = image.attributes.borrow().get("src").map(str::to_string);
        let Some(src) = src.filter(|value| is_remote_mail_image_src(value)) else {
            continue;
        };
        let mut attributes = image.attributes.borrow_mut();
        attributes.remove("src");
        attributes.insert(MAIL_REMOTE_IMAGE_ATTR, src);
        changed = true;
    }

    if changed {
        serialize_html_children(body.as_node())
    } else {
        html.to_string()
    }
}

fn serialize_html_children(node: &kuchikiki::NodeRef) -> String {
    node.children()
        .map(|child| child.to_string())
        .collect::<Vec<_>>()
        .join("")
}

fn raw_message_to_plain_text_fallback(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let body = text
        .split_once("\r\n\r\n")
        .or_else(|| text.split_once("\n\n"))
        .map(|(_, body)| body)
        .unwrap_or(text.as_ref());
    normalize_plain_text(&strip_html_tags(body))
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn normalize_plain_text(input: &str) -> String {
    let mut out = String::new();
    let mut blank_lines = 0;
    for line in input.lines() {
        let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
        let trimmed = collapsed.trim();
        if trimmed.is_empty() {
            blank_lines += 1;
            if blank_lines <= 1 {
                out.push('\n');
            }
        } else {
            blank_lines = 0;
            out.push_str(trimmed);
            out.push('\n');
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::{
        bodystructure_has_attachment, build_smtp_message, decode_imap_utf7,
        decode_mail_header_text, display_name,
        flag_store_query, imap_uid_set, latest_cached_refresh_plan, mail_move_unsupported_message,
        mail_tls_connector, mailbox_from_address, map_imap_command_error, map_imap_login_error,
        next_uid_sync_plan, parent_path, parse_message_body, quoted_imap_search_string,
        sync_completed, sync_fetch_plans, updated_uid_cursors, MailService, RemoteMailAddress,
        RemoteMessageFlag, RemoteOutgoingAttachment, RemoteOutgoingMessage, UidSyncDirection,
        UidSyncPlan,
    };
    use crate::error::AppError;
    use async_imap::error::Error as ImapError;
    use imap_proto::types::{
        BodyContentCommon, BodyContentSinglePart, BodyStructure, ContentDisposition,
        ContentEncoding, ContentType,
    };
    use mongodb::bson::oid::ObjectId;
    use std::borrow::Cow;

    #[test]
    fn account_sync_guard_prevents_overlap_until_dropped() {
        let service = MailService::new();
        let account_id = ObjectId::new();

        let guard = service.try_begin_account_sync(account_id).unwrap();
        assert!(service.is_account_syncing(account_id));
        assert!(service.try_begin_account_sync(account_id).is_none());

        drop(guard);
        assert!(!service.is_account_syncing(account_id));
        assert!(service.try_begin_account_sync(account_id).is_some());
    }

    #[test]
    fn imap_tls_connector_builds_with_selected_crypto_provider() {
        mail_tls_connector().unwrap();
    }

    #[test]
    fn folder_display_name_uses_hierarchy_delimiter() {
        assert_eq!(display_name("INBOX/Projects/Uncloud", Some("/")), "Uncloud");
        assert_eq!(display_name("Archive.2026", Some(".")), "2026");
        assert_eq!(display_name("INBOX", Some("/")), "INBOX");
        assert_eq!(display_name("Flat", None), "Flat");
    }

    #[test]
    fn folder_display_name_decodes_modified_utf7() {
        assert_eq!(display_name("&BCEEPwQwBDw-", Some("/")), "Спам");
        assert_eq!(
            display_name("INBOX/&BCEEPwQwBDw-", Some("/")),
            "Спам"
        );
        assert_eq!(display_name("Drafts", Some("/")), "Drafts");
    }

    #[test]
    fn decode_imap_utf7_handles_ascii_literals_and_edge_cases() {
        assert_eq!(decode_imap_utf7("INBOX"), "INBOX");
        assert_eq!(decode_imap_utf7("Maps &- More"), "Maps & More");
        assert_eq!(decode_imap_utf7("&BCEEPwQwBDw-"), "Спам");
        assert_eq!(decode_imap_utf7("&AOk-tude"), "étude");
        // A malformed shift sequence is preserved rather than dropped.
        assert_eq!(decode_imap_utf7("&notbase64!-x"), "&notbase64!-x");
    }

    #[test]
    fn folder_parent_path_uses_hierarchy_delimiter() {
        assert_eq!(
            parent_path("INBOX/Projects/Uncloud", Some("/")).as_deref(),
            Some("INBOX/Projects")
        );
        assert_eq!(parent_path("INBOX", Some("/")), None);
        assert_eq!(parent_path("Flat", None), None);
    }

    #[test]
    fn flag_store_query_uses_silent_uid_store_terms() {
        assert_eq!(
            flag_store_query(RemoteMessageFlag::Seen, true),
            "+FLAGS.SILENT (\\Seen)"
        );
        assert_eq!(
            flag_store_query(RemoteMessageFlag::Seen, false),
            "-FLAGS.SILENT (\\Seen)"
        );
        assert_eq!(
            flag_store_query(RemoteMessageFlag::Flagged, true),
            "+FLAGS.SILENT (\\Flagged)"
        );
        assert_eq!(
            flag_store_query(RemoteMessageFlag::Flagged, false),
            "-FLAGS.SILENT (\\Flagged)"
        );
    }

    #[test]
    fn imap_uid_set_sorts_and_deduplicates() {
        assert_eq!(imap_uid_set(&[7, 3, 7, 5]).as_deref(), Some("3,5,7"));
        assert_eq!(imap_uid_set(&[]), None);
    }

    #[test]
    fn decode_mail_header_text_decodes_windows_1252_encoded_words() {
        let decoded = decode_mail_header_text(
            "=?Windows-1252?Q?Plakat_=84World_Writing_Systems=93_wieder_erh=E4ltlich?=",
        );

        assert_eq!(
            decoded,
            "Plakat \u{201e}World Writing Systems\u{201c} wieder erh\u{00e4}ltlich"
        );
    }

    #[test]
    fn decode_mail_header_text_decodes_adjacent_encoded_words() {
        let decoded = decode_mail_header_text("=?UTF-8?Q?John_Sm=C3=AEth?= <john@example.com>");

        assert_eq!(decoded, "John Sm\u{00ee}th <john@example.com>");
    }

    #[test]
    fn imap_login_rejection_is_client_facing() {
        let err = map_imap_login_error(ImapError::No("authentication failed".to_string()));

        match err {
            AppError::BadRequest(message) => {
                assert!(message.contains("authentication failed"));
                assert!(message.contains("username or password"));
            }
            other => panic!("expected bad request, got {other:?}"),
        }
    }

    #[test]
    fn imap_connection_loss_is_external_service_error() {
        let err = map_imap_command_error(ImapError::ConnectionLost, "IMAP UID FETCH");

        match err {
            AppError::ExternalService(message) => {
                assert!(message.contains("IMAP UID FETCH"));
                assert!(message.contains("connection was lost"));
            }
            other => panic!("expected external service error, got {other:?}"),
        }
    }

    #[test]
    fn imap_move_unsupported_message_is_explicit() {
        let message = mail_move_unsupported_message();

        assert!(message.contains("does not advertise MOVE"));
        assert!(message.contains("not supported"));
    }

    #[test]
    fn bodystructure_has_attachment_detects_disposition_and_named_parts() {
        let plain_text = BodyStructure::Text {
            common: body_common("TEXT", "PLAIN", None, None),
            other: body_single_part(),
            lines: 1,
            extension: None,
        };
        assert!(!bodystructure_has_attachment(&plain_text));

        let pdf_attachment = BodyStructure::Basic {
            common: body_common(
                "APPLICATION",
                "PDF",
                None,
                Some(("attachment", Some(("filename", "statement.pdf")))),
            ),
            other: body_single_part(),
            extension: None,
        };
        assert!(bodystructure_has_attachment(&pdf_attachment));

        let named_text_attachment = BodyStructure::Text {
            common: body_common("TEXT", "CSV", Some(("name", "export.csv")), None),
            other: body_single_part(),
            lines: 5,
            extension: None,
        };
        assert!(bodystructure_has_attachment(&named_text_attachment));

        let multipart = BodyStructure::Multipart {
            common: body_common("MULTIPART", "MIXED", None, None),
            bodies: vec![plain_text, pdf_attachment],
            extension: None,
        };
        assert!(bodystructure_has_attachment(&multipart));
    }

    fn body_common(
        ty: &'static str,
        subtype: &'static str,
        type_param: Option<(&'static str, &'static str)>,
        disposition: Option<(&'static str, Option<(&'static str, &'static str)>)>,
    ) -> BodyContentCommon<'static> {
        BodyContentCommon {
            ty: ContentType {
                ty: Cow::Borrowed(ty),
                subtype: Cow::Borrowed(subtype),
                params: type_param
                    .map(|(key, value)| vec![(Cow::Borrowed(key), Cow::Borrowed(value))]),
            },
            disposition: disposition.map(|(ty, param)| ContentDisposition {
                ty: Cow::Borrowed(ty),
                params: param.map(|(key, value)| vec![(Cow::Borrowed(key), Cow::Borrowed(value))]),
            }),
            language: None,
            location: None,
        }
    }

    fn body_single_part() -> BodyContentSinglePart<'static> {
        BodyContentSinglePart {
            id: None,
            md5: None,
            description: None,
            transfer_encoding: ContentEncoding::SevenBit,
            octets: 42,
        }
    }

    #[test]
    fn mailbox_from_address_accepts_display_address_syntax() {
        let mailbox = mailbox_from_address(&RemoteMailAddress {
            name: None,
            address: "Example User <user@example.com>".to_string(),
        })
        .unwrap();

        assert_eq!(mailbox.name.as_deref(), Some("Example User"));
        assert_eq!(mailbox.email.to_string(), "user@example.com");
    }

    #[test]
    fn build_smtp_message_requires_valid_recipients() {
        let err = build_smtp_message(RemoteOutgoingMessage {
            message_id: "<test@uncloud.local>".to_string(),
            from: RemoteMailAddress {
                name: Some("Sender".to_string()),
                address: "sender@example.com".to_string(),
            },
            reply_to: None,
            to: vec![RemoteMailAddress {
                name: None,
                address: "not-an-address".to_string(),
            }],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Test".to_string(),
            body_text: "Body".to_string(),
            body_html: None,
            in_reply_to: None,
            references: Vec::new(),
            attachments: Vec::new(),
        })
        .unwrap_err();

        assert!(err.to_string().contains("invalid email address"));
    }

    #[test]
    fn build_smtp_message_omits_bcc_header() {
        let message = build_smtp_message(RemoteOutgoingMessage {
            message_id: "<test@uncloud.local>".to_string(),
            from: RemoteMailAddress {
                name: Some("Sender".to_string()),
                address: "sender@example.com".to_string(),
            },
            reply_to: None,
            to: vec![RemoteMailAddress {
                name: None,
                address: "visible@example.com".to_string(),
            }],
            cc: Vec::new(),
            bcc: vec![RemoteMailAddress {
                name: None,
                address: "hidden@example.com".to_string(),
            }],
            subject: "Test".to_string(),
            body_text: "Body".to_string(),
            body_html: None,
            in_reply_to: None,
            references: Vec::new(),
            attachments: Vec::new(),
        })
        .unwrap();
        let formatted = String::from_utf8(message.formatted()).unwrap();

        assert!(!formatted.contains("Bcc:"));
        assert!(!formatted.contains("hidden@example.com"));
    }

    #[test]
    fn build_smtp_message_includes_reply_chain_headers() {
        let message = build_smtp_message(RemoteOutgoingMessage {
            message_id: "<test@uncloud.local>".to_string(),
            from: RemoteMailAddress {
                name: Some("Sender".to_string()),
                address: "sender@example.com".to_string(),
            },
            reply_to: None,
            to: vec![RemoteMailAddress {
                name: None,
                address: "visible@example.com".to_string(),
            }],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Re: Test".to_string(),
            body_text: "Body".to_string(),
            body_html: None,
            in_reply_to: Some("<original@example.com>".to_string()),
            references: vec![
                "<root@example.com>".to_string(),
                "<original@example.com>".to_string(),
            ],
            attachments: Vec::new(),
        })
        .unwrap();
        let formatted = String::from_utf8(message.formatted()).unwrap();

        assert!(formatted.contains("In-Reply-To: <original@example.com>"));
        assert!(formatted.contains("References: <root@example.com> <original@example.com>"));
    }

    #[test]
    fn build_smtp_message_encodes_non_ascii_subject() {
        let subject = "Plakat \u{201e}World Writing Systems\u{201c} wieder erh\u{00e4}ltlich";
        let message = build_smtp_message(RemoteOutgoingMessage {
            message_id: "<test@uncloud.local>".to_string(),
            from: RemoteMailAddress {
                name: Some("Sender".to_string()),
                address: "sender@example.com".to_string(),
            },
            reply_to: None,
            to: vec![RemoteMailAddress {
                name: None,
                address: "visible@example.com".to_string(),
            }],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: subject.to_string(),
            body_text: "Body".to_string(),
            body_html: None,
            in_reply_to: None,
            references: Vec::new(),
            attachments: Vec::new(),
        })
        .unwrap();
        let formatted = message.formatted();
        let parsed = mail_parser::MessageParser::default()
            .parse(&formatted)
            .unwrap();

        assert_eq!(parsed.subject(), Some(subject));
    }

    #[test]
    fn build_smtp_message_uses_multipart_alternative_for_html() {
        let message = build_smtp_message(RemoteOutgoingMessage {
            message_id: "<test@uncloud.local>".to_string(),
            from: RemoteMailAddress {
                name: Some("Sender".to_string()),
                address: "sender@example.com".to_string(),
            },
            reply_to: None,
            to: vec![RemoteMailAddress {
                name: None,
                address: "visible@example.com".to_string(),
            }],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Test".to_string(),
            body_text: "Plain body".to_string(),
            body_html: Some("<p><strong>HTML body</strong></p>".to_string()),
            in_reply_to: None,
            references: Vec::new(),
            attachments: Vec::new(),
        })
        .unwrap();
        let formatted = String::from_utf8(message.formatted()).unwrap();

        assert!(formatted.contains("Content-Type: multipart/alternative;"));
        assert!(formatted.contains("Content-Type: text/plain; charset=utf-8"));
        assert!(formatted.contains("Content-Type: text/html; charset=utf-8"));
        assert!(formatted.contains("Plain body"));
        assert!(formatted.contains("<strong>HTML body</strong>"));
    }

    #[test]
    fn build_smtp_message_uses_multipart_mixed_for_attachments() {
        let message = build_smtp_message(RemoteOutgoingMessage {
            message_id: "<test@uncloud.local>".to_string(),
            from: RemoteMailAddress {
                name: Some("Sender".to_string()),
                address: "sender@example.com".to_string(),
            },
            reply_to: None,
            to: vec![RemoteMailAddress {
                name: None,
                address: "visible@example.com".to_string(),
            }],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Test".to_string(),
            body_text: "Plain body".to_string(),
            body_html: Some("<p><strong>HTML body</strong></p>".to_string()),
            in_reply_to: None,
            references: Vec::new(),
            attachments: vec![RemoteOutgoingAttachment {
                filename: "note.txt".to_string(),
                content_type: "text/plain".to_string(),
                data: b"attached text".to_vec(),
            }],
        })
        .unwrap();
        let formatted = String::from_utf8(message.formatted()).unwrap();

        assert!(formatted.contains("Content-Type: multipart/mixed;"));
        assert!(formatted.contains("Content-Type: multipart/alternative;"));
        assert!(formatted.contains("Content-Type: text/plain;"));
        assert!(formatted.contains("Content-Disposition: attachment; filename=\"note.txt\""));
        assert!(formatted.contains("attached text"));
    }

    #[test]
    fn quoted_imap_search_string_escapes_special_chars() {
        assert_eq!(
            quoted_imap_search_string(r#"<a"b\c@example.com>"#).unwrap(),
            r#""<a\"b\\c@example.com>""#
        );
        assert!(quoted_imap_search_string("bad\r\nvalue").is_err());
    }

    #[test]
    fn next_uid_sync_plan_starts_with_latest_window() {
        assert_eq!(
            next_uid_sync_plan(None, None, Some(101), 10),
            Some(UidSyncPlan {
                start: 91,
                end: 100,
                direction: UidSyncDirection::Latest,
            })
        );
        assert_eq!(
            next_uid_sync_plan(None, Some(50), Some(101), 10),
            Some(UidSyncPlan {
                start: 91,
                end: 100,
                direction: UidSyncDirection::Latest,
            })
        );
        assert_eq!(next_uid_sync_plan(None, None, Some(1), 5), None);
        assert_eq!(next_uid_sync_plan(None, None, None, 5), None);
    }

    #[test]
    fn next_uid_sync_plan_prioritizes_new_mail_then_backfills() {
        assert_eq!(
            next_uid_sync_plan(Some(91), Some(100), Some(106), 3),
            Some(UidSyncPlan {
                start: 101,
                end: 103,
                direction: UidSyncDirection::Newer,
            })
        );
        assert_eq!(
            next_uid_sync_plan(Some(91), Some(105), Some(106), 3),
            Some(UidSyncPlan {
                start: 88,
                end: 90,
                direction: UidSyncDirection::Older,
            })
        );
    }

    #[test]
    fn next_uid_sync_plan_refreshes_latest_window_when_complete() {
        assert_eq!(
            next_uid_sync_plan(Some(1), Some(105), Some(106), 3),
            Some(UidSyncPlan {
                start: 103,
                end: 105,
                direction: UidSyncDirection::Refresh,
            })
        );
    }

    #[test]
    fn latest_cached_refresh_plan_stays_inside_cached_window() {
        assert_eq!(
            latest_cached_refresh_plan(Some(91), Some(105), 10),
            Some(UidSyncPlan {
                start: 96,
                end: 105,
                direction: UidSyncDirection::Refresh,
            })
        );
        assert_eq!(
            latest_cached_refresh_plan(Some(101), Some(105), 10),
            Some(UidSyncPlan {
                start: 101,
                end: 105,
                direction: UidSyncDirection::Refresh,
            })
        );
        assert_eq!(latest_cached_refresh_plan(None, Some(105), 10), None);
    }

    #[test]
    fn sync_fetch_plans_refresh_latest_cached_window_during_backfill() {
        let primary = Some(UidSyncPlan {
            start: 81,
            end: 90,
            direction: UidSyncDirection::Older,
        });

        assert_eq!(
            sync_fetch_plans(primary, Some(91), Some(105), 3),
            vec![
                UidSyncPlan {
                    start: 81,
                    end: 90,
                    direction: UidSyncDirection::Older,
                },
                UidSyncPlan {
                    start: 103,
                    end: 105,
                    direction: UidSyncDirection::Refresh,
                },
            ]
        );
    }

    #[test]
    fn uid_sync_cursor_updates_match_scan_direction() {
        assert_eq!(
            updated_uid_cursors(
                None,
                None,
                Some(UidSyncPlan {
                    start: 91,
                    end: 100,
                    direction: UidSyncDirection::Latest,
                })
            ),
            (Some(91), Some(100))
        );
        assert_eq!(
            updated_uid_cursors(
                Some(91),
                Some(100),
                Some(UidSyncPlan {
                    start: 101,
                    end: 105,
                    direction: UidSyncDirection::Newer,
                })
            ),
            (Some(91), Some(105))
        );
        assert_eq!(
            updated_uid_cursors(
                Some(91),
                Some(105),
                Some(UidSyncPlan {
                    start: 81,
                    end: 90,
                    direction: UidSyncDirection::Older,
                })
            ),
            (Some(81), Some(105))
        );
        assert_eq!(
            updated_uid_cursors(
                Some(1),
                Some(105),
                Some(UidSyncPlan {
                    start: 103,
                    end: 105,
                    direction: UidSyncDirection::Refresh,
                })
            ),
            (Some(1), Some(105))
        );
        assert!(sync_completed(Some(1), Some(105), Some(106)));
        assert!(!sync_completed(Some(2), Some(105), Some(106)));
        assert!(!sync_completed(Some(1), Some(104), Some(106)));
    }

    #[test]
    fn parse_message_body_decodes_text_and_sanitizes_html() {
        let raw = b"Subject: Hi\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<html><body><p onclick=\"bad()\">Hello</p><script>alert(1)</script><img src=\"https://example.com/pixel.png\" srcset=\"https://example.com/large.png 2x\" alt=\"pixel\"><img src=\"cid:logo@example.com\" alt=\"logo\"><img src=\"javascript:alert(1)\" alt=\"bad\"><a href=\"/local\">Local</a><a href=\"https://example.com\">Example</a><p>World</p></body></html>";
        let body = parse_message_body(raw);

        let text = body.text.as_deref().unwrap_or_default();
        assert!(text.contains("Hello"));
        assert!(text.contains("World"));
        assert!(!text.contains("alert"));
        let html = body.html.as_deref().unwrap_or_default();
        assert!(html.contains("Hello"));
        assert!(html.contains("World"));
        assert!(!html.contains("script"));
        assert!(!html.contains("onclick"));
        assert!(!html.contains("<img src=\"https://example.com/pixel.png\""));
        assert!(!html.contains("srcset"));
        assert!(html.contains("data-uc-remote-src=\"https://example.com/pixel.png\""));
        assert!(html.contains("src=\"cid:logo@example.com\""));
        assert!(!html.contains("javascript:alert"));
        assert!(!html.contains("/local"));
        assert!(html.contains("https://example.com"));
    }

    #[test]
    fn parse_message_body_falls_back_when_parser_cannot_find_a_body() {
        let raw = b"";
        let body = parse_message_body(raw);

        assert_eq!(body.text.as_deref(), Some(""));
        assert_eq!(body.html, None);
    }

    #[test]
    fn parse_message_body_extracts_attachments() {
        let raw = b"Subject: File\r\nContent-Type: multipart/mixed; boundary=\"x\"\r\n\r\n--x\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nSee attached.\r\n--x\r\nContent-Type: text/plain; name=\"note.txt\"\r\nContent-Disposition: attachment; filename=\"note.txt\"\r\n\r\nhello attachment\r\n--x--\r\n";
        let body = parse_message_body(raw);

        assert_eq!(body.attachments.len(), 1);
        let attachment = &body.attachments[0];
        assert_eq!(attachment.filename.as_deref(), Some("note.txt"));
        assert_eq!(attachment.content_type.as_deref(), Some("text/plain"));
        assert_eq!(attachment.disposition.as_deref(), Some("attachment"));
        assert_eq!(attachment.data, b"hello attachment");
    }
}
