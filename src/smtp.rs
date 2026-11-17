//! Minimal SMTP server that accepts every message and stores it.
//!
//! No TLS, accepts any AUTH credentials, delivers a copy to every envelope
//! recipient (so BCC works). Meant for local/test use only.

use std::{sync::Arc, time::Duration};

use mail_parser::MessageParser;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    time::timeout,
};

use crate::store::{Channel, NewMessage, Store};

const MAX_LINE: u64 = 64 * 1024;
const MAX_MESSAGE: usize = 25 * 1024 * 1024;
const IDLE: Duration = Duration::from_secs(300);

pub async fn serve(listener: TcpListener, store: Arc<Store>) {
    loop {
        match listener.accept().await {
            Ok((sock, peer)) => {
                let store = store.clone();
                tokio::spawn(async move {
                    if let Err(e) = handle(sock, store).await {
                        tracing::debug!(%peer, error = %e, "smtp session ended with error");
                    }
                });
            }
            Err(e) => {
                tracing::warn!(error = %e, "smtp accept failed");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

/// Reads one line (including the trailing `\n`), capped at `MAX_LINE` bytes.
/// Returns `None` on EOF or idle timeout.
async fn read_line<R: AsyncRead + Unpin>(r: &mut BufReader<R>, buf: &mut Vec<u8>) -> std::io::Result<Option<()>> {
    buf.clear();
    let read = timeout(IDLE, (&mut *r).take(MAX_LINE).read_until(b'\n', buf)).await;
    match read {
        Ok(Ok(0)) | Err(_) => Ok(None),
        Ok(Ok(_)) => Ok(Some(())),
        Ok(Err(e)) => Err(e),
    }
}

fn angle_addr(arg: &str) -> String {
    // "MAIL FROM:<a@b> SIZE=123" → "a@b"
    let arg = arg.trim();
    match (arg.find('<'), arg.find('>')) {
        (Some(s), Some(e)) if e > s => arg[s + 1..e].trim().to_string(),
        _ => arg.split_whitespace().next().unwrap_or("").to_string(),
    }
}

async fn handle(sock: TcpStream, store: Arc<Store>) -> std::io::Result<()> {
    let (r, mut w) = sock.into_split();
    let mut r = BufReader::new(r);
    let mut line = Vec::new();
    let mut from: Option<String> = None;
    let mut rcpts: Vec<String> = Vec::new();

    w.write_all(b"220 rguard ESMTP ready (test server, mail is not delivered)\r\n").await?;

    while read_line(&mut r, &mut line).await?.is_some() {
        let text = String::from_utf8_lossy(&line);
        let cmd = text.trim_end_matches(['\r', '\n']);
        let upper = cmd.to_ascii_uppercase();
        let verb = upper.split_whitespace().next().unwrap_or("");

        match verb {
            "EHLO" => {
                w.write_all(
                    b"250-rguard\r\n250-PIPELINING\r\n250-8BITMIME\r\n250-SMTPUTF8\r\n250-SIZE 26214400\r\n250 AUTH PLAIN LOGIN\r\n",
                )
                .await?
            }
            "HELO" => w.write_all(b"250 rguard\r\n").await?,
            "MAIL" if upper.starts_with("MAIL FROM:") => {
                from = Some(angle_addr(&cmd[10..])).filter(|s| !s.is_empty());
                rcpts.clear();
                w.write_all(b"250 OK\r\n").await?
            }
            "RCPT" if upper.starts_with("RCPT TO:") => {
                let to = angle_addr(&cmd[8..]);
                if to.is_empty() {
                    w.write_all(b"501 Bad recipient\r\n").await?
                } else {
                    rcpts.push(to);
                    w.write_all(b"250 OK\r\n").await?
                }
            }
            "DATA" => {
                if rcpts.is_empty() {
                    w.write_all(b"503 RCPT first\r\n").await?;
                    continue;
                }
                w.write_all(b"354 End data with <CR><LF>.<CR><LF>\r\n").await?;
                let mut data = Vec::new();
                let mut too_big = false;
                loop {
                    if read_line(&mut r, &mut line).await?.is_none() {
                        return Ok(());
                    }
                    if line == b".\r\n" || line == b".\n" {
                        break;
                    }
                    if too_big {
                        continue;
                    }
                    // Undo dot-stuffing.
                    let chunk = if line.starts_with(b"..") { &line[1..] } else { &line[..] };
                    data.extend_from_slice(chunk);
                    too_big = data.len() > MAX_MESSAGE;
                }
                if too_big {
                    w.write_all(b"552 Message too large\r\n").await?;
                } else {
                    let n = deliver(&store, from.as_deref(), &rcpts, &data);
                    w.write_all(format!("250 OK queued for {n} recipient(s)\r\n").as_bytes()).await?;
                }
                from = None;
                rcpts.clear();
            }
            "AUTH" => {
                // Accept any credentials. Consume the continuation lines a
                // client sends when it has no initial response.
                let parts: Vec<&str> = cmd.split_whitespace().collect();
                let mech = parts.get(1).map(|m| m.to_ascii_uppercase()).unwrap_or_default();
                match (mech.as_str(), parts.len()) {
                    ("PLAIN", 2) => {
                        w.write_all(b"334 \r\n").await?;
                        read_line(&mut r, &mut line).await?;
                    }
                    ("LOGIN", 2) => {
                        w.write_all(b"334 VXNlcm5hbWU6\r\n").await?;
                        read_line(&mut r, &mut line).await?;
                        w.write_all(b"334 UGFzc3dvcmQ6\r\n").await?;
                        read_line(&mut r, &mut line).await?;
                    }
                    ("LOGIN", _) => {
                        w.write_all(b"334 UGFzc3dvcmQ6\r\n").await?;
                        read_line(&mut r, &mut line).await?;
                    }
                    _ => {}
                }
                w.write_all(b"235 Authentication successful\r\n").await?
            }
            "RSET" => {
                from = None;
                rcpts.clear();
                w.write_all(b"250 OK\r\n").await?
            }
            "NOOP" => w.write_all(b"250 OK\r\n").await?,
            "VRFY" => w.write_all(b"252 Cannot verify, but will accept\r\n").await?,
            "STARTTLS" => w.write_all(b"454 TLS not available on this test server\r\n").await?,
            "QUIT" => {
                w.write_all(b"221 Bye\r\n").await?;
                return Ok(());
            }
            "" => w.write_all(b"500 Empty command\r\n").await?,
            _ => w.write_all(b"502 Command not implemented\r\n").await?,
        }
    }
    Ok(())
}

/// Parses raw RFC 5322 data and stores one copy per envelope recipient.
pub fn deliver(store: &Store, envelope_from: Option<&str>, rcpts: &[String], raw: &[u8]) -> usize {
    let parsed = MessageParser::default().parse(raw);
    let (subject, header_from, text, html) = match &parsed {
        Some(m) => (
            m.subject().map(str::to_string),
            m.from().and_then(|l| l.first()).and_then(|mb| mb.address().map(str::to_string)),
            m.body_text(0).map(|c| c.into_owned()),
            // body_html() synthesises HTML from plain text; keep it only for real HTML mail.
            has_html_part(raw).then(|| m.body_html(0).map(|c| c.into_owned())).flatten(),
        ),
        None => (None, None, Some(String::from_utf8_lossy(raw).into_owned()), None),
    };
    let from = header_from.or_else(|| envelope_from.map(str::to_string));
    for to in rcpts {
        store.deliver(NewMessage {
            channel: Channel::Email,
            provider: "smtp",
            to: to.clone(),
            from: from.clone(),
            subject: subject.clone(),
            body: text.clone().unwrap_or_default(),
            html: html.clone(),
        });
    }
    rcpts.len()
}

fn has_html_part(raw: &[u8]) -> bool {
    raw.windows(9).any(|w| w.eq_ignore_ascii_case(b"text/html"))
}
