//! `wf_foundation::mail::send` against a scripted SMTP server: the envelope
//! and headers nodemailer would send, a permanent refusal (one attempt), a
//! transient one (retried, then failed) and the unconfigured case.

use std::sync::{Arc, Mutex};

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use wf_foundation::mail::{
    MailConfig, MailInput, OutgoingAttachment, SendResult, send_wellfriend_mail,
};

async fn send(input: &MailInput) -> Result<SendResult, String> {
    send_wellfriend_mail(&MailConfig::from_env(), input)
        .await
        .map_err(|thrown| thrown.to_string())
}

#[derive(Default, Clone)]
struct Seen {
    sessions: usize,
    commands: Vec<String>,
    data: String,
}

/// Accepts connections forever; `rcpt_reply` answers every RCPT TO.
async fn smtp_server(rcpt_reply: &'static str) -> (u16, Arc<Mutex<Seen>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let shared = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            let seen = shared.clone();
            tokio::spawn(async move {
                seen.lock().unwrap().sessions += 1;
                let (read, mut write) = socket.into_split();
                let mut lines = BufReader::new(read).lines();
                write.write_all(b"220 fake ESMTP\r\n").await.unwrap();
                let mut in_data = false;
                while let Ok(Some(line)) = lines.next_line().await {
                    if in_data {
                        if line == "." {
                            in_data = false;
                            write.write_all(b"250 queued\r\n").await.unwrap();
                        } else {
                            let mut seen = seen.lock().unwrap();
                            seen.data.push_str(&line);
                            seen.data.push('\n');
                        }
                        continue;
                    }
                    seen.lock().unwrap().commands.push(line.clone());
                    let upper = line.to_ascii_uppercase();
                    let reply: &[u8] = if upper.starts_with("EHLO") {
                        b"250-fake\r\n250-AUTH PLAIN LOGIN\r\n250 8BITMIME\r\n"
                    } else if upper.starts_with("AUTH") {
                        b"235 ok\r\n"
                    } else if upper.starts_with("MAIL") {
                        b"250 ok\r\n"
                    } else if upper.starts_with("RCPT") {
                        rcpt_reply.as_bytes()
                    } else if upper.starts_with("DATA") {
                        in_data = true;
                        b"354 go\r\n"
                    } else if upper.starts_with("QUIT") {
                        let _ = write.write_all(b"221 bye\r\n").await;
                        return;
                    } else {
                        b"250 ok\r\n"
                    };
                    if write.write_all(reply).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    (port, seen)
}

fn configure(port: u16) {
    // SAFETY: this test binary runs one test, which owns the environment.
    unsafe {
        std::env::set_var("SMTP_HOST", "127.0.0.1");
        std::env::set_var("SMTP_PORT", port.to_string());
        std::env::set_var("SMTP_USER", "support@wellfriend.dev");
        std::env::set_var("SMTP_PASSWORD", "secret");
        std::env::set_var("SMTP_SEND_ATTEMPTS", "2");
        std::env::set_var("SMTP_SOCKET_TIMEOUT_MS", "5000");
    }
}

fn input(to: &str) -> MailInput {
    MailInput {
        to: to.into(),
        subject: "Your Wellfriend file is ready".into(),
        html: "<p>Hello</p>".into(),
        text: "Hello".into(),
        from_name: Some("Ada via Wellfriend".into()),
        reply_to: Some("Ada@Example.test".into()),
        attachments: vec![OutgoingAttachment {
            filename: "result.pdf".into(),
            content: b"%PDF-1.7".to_vec(),
            content_type: Some("application/pdf".into()),
        }],
        ..MailInput::default()
    }
}

#[tokio::test]
async fn delivers_retries_and_refuses_like_sendwellfriendmail() {
    // Not configured: no password.
    // SAFETY: as above.
    unsafe {
        for name in ["SMTP_PASSWORD", "SMTP_PASS", "SUPPORT_EMAIL_PASSWORD"] {
            std::env::remove_var(name);
        }
    }
    assert_eq!(
        send(&input("bob@example.test")).await.unwrap(),
        SendResult::Failed {
            code: "mail_not_configured",
            message: "Email delivery is not configured.".into()
        }
    );

    let (port, seen) = smtp_server("250 ok\r\n").await;
    configure(port);
    let sent = send(&input(" Bob@Example.TEST ")).await.unwrap();
    let SendResult::Sent { message_id } = sent else {
        panic!("{sent:?}")
    };
    assert!(message_id.starts_with('<') && message_id.ends_with("@wellfriend.dev>"));
    let seen = seen.lock().unwrap().clone();
    assert!(
        seen.commands
            .iter()
            .any(|c| c == "MAIL FROM:<support@wellfriend.dev>"
                || c.starts_with("MAIL FROM:<support@wellfriend.dev>")),
        "{:?}",
        seen.commands
    );
    assert!(
        seen.commands
            .iter()
            .any(|c| c.starts_with("RCPT TO:<bob@example.test>")),
        "{:?}",
        seen.commands
    );
    assert!(
        seen.commands
            .iter()
            .any(|c| c.starts_with("EHLO wellfriend.dev")),
        "{:?}",
        seen.commands
    );
    for header in [
        "From: \"Ada via Wellfriend\" <noreply@wellfriend.dev>",
        "Sender: support@wellfriend.dev",
        "Reply-To: ada@example.test",
        "To: bob@example.test",
        "Subject: Your Wellfriend file is ready",
    ] {
        assert!(
            seen.data.contains(header),
            "missing {header} in\n{}",
            seen.data
        );
    }
    assert!(
        seen.data.contains(&format!("Message-ID: {message_id}")),
        "{}",
        seen.data
    );
    assert!(
        seen.data.contains("filename=\"result.pdf\""),
        "{}",
        seen.data
    );

    // A permanent refusal: one attempt, delivery_failed.
    let (port, seen) = smtp_server("550 no such user\r\n").await;
    configure(port);
    assert_eq!(
        send(&input("bob@example.test")).await.unwrap(),
        SendResult::Failed {
            code: "delivery_failed",
            message: "Email delivery failed.".into()
        }
    );
    assert_eq!(seen.lock().unwrap().sessions, 1);

    // A transient refusal: retried up to SMTP_SEND_ATTEMPTS (2), then failed.
    let (port, seen) = smtp_server("451 try again later\r\n").await;
    configure(port);
    assert_eq!(
        send(&input("bob@example.test")).await.unwrap(),
        SendResult::Failed {
            code: "delivery_failed",
            message: "Email delivery failed.".into()
        }
    );
    assert_eq!(seen.lock().unwrap().sessions, 2);

    // Invalid input never reaches the server; a line break in the sender name throws.
    assert_eq!(
        send(&input("not-an-address")).await.unwrap(),
        SendResult::Failed {
            code: "invalid_recipient",
            message: "Recipient email is invalid.".into()
        }
    );
    let mut broken = input("bob@example.test");
    broken.from_name = Some("Ada\r\nBcc: x".into());
    assert_eq!(
        send(&broken).await.unwrap_err(),
        "display name contains invalid line breaks."
    );
}
