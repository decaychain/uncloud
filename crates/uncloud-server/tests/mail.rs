//! The mail client against a real IMAP and SMTP server (GreenMail).

mod common;

use base64::Engine;
use common::TestApp;
use mongodb::bson::doc;
use serde_json::{json, Value};
use testcontainers::{runners::AsyncRunner, ContainerAsync, GenericImage, ImageExt};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

const USER: &str = "anna@example.org";
const PASSWORD: &str = "secret";

struct MailServer {
    imap: u16,
    smtp: u16,
    _container: ContainerAsync<GenericImage>,
}

impl MailServer {
    async fn start() -> Self {
        let container = GenericImage::new("greenmail/standalone", "2.1.5")
            .with_exposed_port(3143.into())
            .with_exposed_port(3025.into())
            .with_env_var(
                "GREENMAIL_OPTS",
                format!(
                    "-Dgreenmail.setup.test.smtp -Dgreenmail.setup.test.imap \
                     -Dgreenmail.hostname=0.0.0.0 -Dgreenmail.users.login=email \
                     -Dgreenmail.users={}:{PASSWORD}@example.org",
                    USER.split('@').next().unwrap()
                ),
            )
            .start()
            .await
            .expect("GreenMail container failed to start");
        let server = Self {
            imap: container.get_host_port_ipv4(3143).await.unwrap(),
            smtp: container.get_host_port_ipv4(3025).await.unwrap(),
            _container: container,
        };
        for port in [server.imap, server.smtp] {
            let mut ready = false;
            for _ in 0..240 {
                if Self::talk(port, &[]).await.is_ok() {
                    ready = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
            assert!(ready, "GreenMail did not become ready");
        }
        server
    }

    /// Waits for the greeting, then sends each line and waits for its reply.
    async fn talk(port: u16, lines: &[&str]) -> std::io::Result<()> {
        let mut stream = BufReader::new(TcpStream::connect(("127.0.0.1", port)).await?);
        let mut reply = String::new();
        if stream.read_line(&mut reply).await? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        for line in lines {
            stream.write_all(format!("{line}\r\n").as_bytes()).await?;
            reply.clear();
            stream.read_line(&mut reply).await?;
            assert!(
                reply.starts_with(['2', '3']),
                "SMTP refused {line:?}: {reply}"
            );
        }
        Ok(())
    }

    async fn deliver(&self, message: &str) {
        Self::talk(
            self.smtp,
            &[
                "HELO test",
                "MAIL FROM:<jane@example.org>",
                &format!("RCPT TO:<{USER}>"),
                "DATA",
                &format!("{}\r\n.", message.replace('\n', "\r\n")),
            ],
        )
        .await
        .unwrap();
    }
}

const MESSAGE: &str = "From: Jane <jane@example.org>
Reply-To: Team <team@example.org>
To: anna@example.org
Subject: Plans
Message-ID: <plans@example.org>
MIME-Version: 1.0
Content-Type: multipart/mixed; boundary=\"b\"

--b
Content-Type: text/plain

See the notes.
--b
Content-Type: text/plain; name=\"notes.txt\"
Content-Disposition: attachment; filename=\"notes.txt\"

remember the milk
--b--";

async fn get(app: &TestApp, path: &str) -> Value {
    let response = app.server.get(path).await;
    response.assert_status_ok();
    response.json()
}

async fn post(app: &TestApp, path: &str, body: Value) -> Value {
    let response = app.server.post(path).json(&body).await;
    assert!(
        response.status_code().is_success(),
        "{path}: {}",
        response.text()
    );
    response.json()
}

#[tokio::test]
async fn synced_mail_can_be_read_forwarded_and_synced_again() {
    let mail = MailServer::start().await;
    let app = TestApp::with_config(|config| {
        config.secrets.master_key =
            Some(base64::engine::general_purpose::STANDARD.encode([7u8; 32]));
    })
    .await;
    app.register_and_login("anna").await;
    mail.deliver(MESSAGE).await;

    let server = |port: u16| json!({"host": "127.0.0.1", "port": port, "security": "plain", "username": USER});
    let account = post(
        &app,
        "/api/mail/accounts",
        json!({
            "display_name": "Anna", "email_address": USER,
            "imap": server(mail.imap), "smtp": server(mail.smtp),
            "sync_enabled": false,
        }),
    )
    .await;
    let account_path = format!("/api/mail/accounts/{}", account["id"].as_str().unwrap());
    let identities = get(&app, "/api/mail/identities").await;
    let identity = format!(
        "/api/mail/identities/{}",
        identities[0]["id"].as_str().unwrap()
    );
    for (sent, stored) in [("Kind regards", json!("Kind regards")), ("", Value::Null)] {
        let response = app
            .server
            .put(&identity)
            .json(&json!({"signature": sent}))
            .await;
        assert_eq!(response.json::<Value>()["signature"], stored);
    }
    app.server
        .put(&format!("{account_path}/credential"))
        .json(&json!({"password": PASSWORD}))
        .await
        .assert_status_ok();
    let folders = post(&app, &format!("{account_path}/folders/refresh"), json!({})).await;
    let inbox = folders
        .as_array()
        .unwrap()
        .iter()
        .find(|folder| folder["path"] == "INBOX")
        .expect("INBOX");
    let folder_path = format!("{account_path}/folders/{}", inbox["id"].as_str().unwrap());
    post(&app, &format!("{folder_path}/sync"), json!({})).await;

    let list = get(&app, &format!("{folder_path}/messages")).await;
    let summary = &list["messages"][0];
    assert_eq!(summary["reply_to"][0]["address"], "team@example.org");
    assert_eq!(summary["reply_to"][0]["name"], "Team");

    let message_path = format!("/api/mail/messages/{}", summary["id"].as_str().unwrap());
    let opened = get(&app, &message_path).await;
    assert!(opened["body_text"]
        .as_str()
        .unwrap()
        .contains("See the notes."));
    let attachment = &opened["attachments"][0];
    let download = format!(
        "/api/mail/attachments/{}/download",
        attachment["id"].as_str().unwrap()
    );
    assert_eq!(
        app.server.get(&download).await.text().trim(),
        "remember the milk"
    );

    // A new sync must not forget what was downloaded: links to attachments
    // that are already on screen would stop working.
    let messages = app
        .db
        .collection::<mongodb::bson::Document>("mail_messages");
    let stored = messages.find_one(doc! {}).await.unwrap().unwrap();
    assert!(stored.get_str("text_storage_path").is_ok());
    post(&app, &format!("{folder_path}/sync"), json!({})).await;
    app.server.get(&download).await.assert_status_ok();
    let again = messages.find_one(doc! {}).await.unwrap().unwrap();
    assert_eq!(
        again.get("text_storage_path"),
        stored.get("text_storage_path")
    );

    let draft = post(
        &app,
        &format!("{account_path}/drafts"),
        json!({"mode": "forward", "source_message_id": summary["id"], "subject": "Fwd: Plans"}),
    )
    .await;
    let draft_path = format!("/api/mail/drafts/{}", draft["id"].as_str().unwrap());
    let copied = post(&app, &format!("{draft_path}/source-attachments"), json!({})).await;
    assert_eq!(copied.as_array().unwrap().len(), 1);
    assert_eq!(copied[0]["filename"], "notes.txt");

    // A missing second blob must roll back only this attempt. The original
    // attachment remains and the first source must not appear twice.
    let sources = app
        .db
        .collection::<mongodb::bson::Document>("mail_attachments");
    let mut missing = sources.find_one(doc! {}).await.unwrap().unwrap();
    missing.remove("_id");
    missing.insert("created_at", mongodb::bson::DateTime::now());
    missing.insert("storage_path", "missing-source-blob");
    missing.insert("filename", "missing.txt");
    let extra = sources.insert_one(missing).await.unwrap();
    let failed = app
        .server
        .post(&format!("{draft_path}/source-attachments"))
        .await;
    assert!(!failed.status_code().is_success());
    let drafts = get(&app, &format!("{account_path}/drafts")).await;
    assert_eq!(drafts[0]["attachments"].as_array().unwrap().len(), 1);
    assert_eq!(drafts[0]["attachments"][0]["id"], copied[0]["id"]);
    sources
        .delete_one(doc! { "_id": extra.inserted_id })
        .await
        .unwrap();

    // Check actual delivery, including compatibility with clients that omit
    // the selection and expect every attachment on the draft.
    for (subject, count) in [("Explicitly empty", 0), ("Omitted selection", 1)] {
        let outgoing = post(
            &app,
            &format!("{account_path}/drafts"),
            json!({"mode":"forward","source_message_id":summary["id"],"subject":subject}),
        )
        .await;
        let path = format!(
            "/api/mail/drafts/{}/source-attachments",
            outgoing["id"].as_str().unwrap()
        );
        post(&app, &path, json!({})).await;
        let mut request = json!({"draft_id": outgoing["id"], "to":[{"address":USER}], "subject":subject,"body_text":"Test delivery"});
        if count == 0 {
            request["attachment_ids"] = json!([]);
        }
        post(&app, &format!("{account_path}/send"), request).await;
        post(&app, &format!("{folder_path}/sync"), json!({})).await;
        let inbox = get(&app, &format!("{folder_path}/messages")).await;
        let received = inbox["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["subject"] == subject)
            .expect("delivered message");
        let body = get(
            &app,
            &format!("/api/mail/messages/{}", received["id"].as_str().unwrap()),
        )
        .await;
        assert_eq!(body["attachments"].as_array().unwrap().len(), count);
    }

    // Someone else may not copy from this draft.
    app.register_and_login("mallory").await;
    app.server
        .post(&format!("{draft_path}/source-attachments"))
        .await
        .assert_status_not_found();
    app.cleanup().await;
}
