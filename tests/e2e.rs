//! End-to-end tests: boot the real server on random ports and drive it over
//! HTTP and SMTP, the way an app under test and its test suite would.

use std::time::Duration;

use r_guard::{Config, Server, StoreConfig};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
};

async fn boot(store: StoreConfig) -> (Server, reqwest::Client, String) {
    let cfg = Config {
        http_addr: ([127, 0, 0, 1], 0).into(),
        smtp_addr: ([127, 0, 0, 1], 0).into(),
        sweep_interval: Duration::from_millis(50),
        store,
    };
    let server = r_guard::start(cfg).await.unwrap();
    let base = server.http_url();
    (server, reqwest::Client::new(), base)
}

async fn get(client: &reqwest::Client, url: String) -> (u16, Value) {
    let r = client.get(url).send().await.unwrap();
    (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bulk_run_twilio_1000_identities() {
    let (_server, client, base) = boot(StoreConfig::default()).await;
    const N: usize = 1000;

    let run: Value = client
        .post(format!("{base}/api/runs"))
        .json(&json!({ "count": N, "label": "bulk" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let run_id = run["id"].as_str().unwrap().to_string();
    let identities = run["identities"].as_array().unwrap().clone();
    assert_eq!(identities.len(), N);

    // The "app under test" sends one OTP per identity through the Twilio SDK
    // path, all at once; the "test suite" waits for each code concurrently.
    let mut tasks = Vec::new();
    for ident in identities {
        let (client, base, run_id) = (client.clone(), base.clone(), run_id.clone());
        tasks.push(tokio::spawn(async move {
            let index = ident["index"].as_u64().unwrap();
            let phone = ident["phone"].as_str().unwrap().to_string();
            let code = format!("{:06}", 100_000 + index);

            let waiter = {
                let (client, base, run_id) = (client.clone(), base.clone(), run_id.clone());
                tokio::spawn(async move {
                    get(&client, format!("{base}/api/runs/{run_id}/identities/{index}/otp?channel=sms&wait=20s")).await
                })
            };
            let sent = client
                .post(format!("{base}/2010-04-01/Accounts/ACtest/Messages.json"))
                .form(&[("To", phone.as_str()), ("From", "+15005550006"), ("Body", &format!("Your Acme code is {code}"))])
                .send()
                .await
                .unwrap();
            assert_eq!(sent.status().as_u16(), 201);
            let twilio: Value = sent.json().await.unwrap();
            assert_eq!(twilio["status"], "queued");
            assert!(twilio["sid"].as_str().unwrap().starts_with("SM"));

            let (status, body) = waiter.await.unwrap();
            assert_eq!(status, 200, "{body}");
            assert_eq!(body["code"], code);
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }

    let (_, report) = get(&client, format!("{base}/api/runs/{run_id}/report")).await;
    assert_eq!(report["sms"]["identities_received"], N);
    assert_eq!(report["sms"]["identities_with_otp"], N);
    assert_eq!(report["sms"]["identities_missing"], 0);
}

#[tokio::test]
async fn otp_wait_blocks_then_times_out() {
    let (_server, client, base) = boot(StoreConfig::default()).await;

    let waiter = {
        let (client, base) = (client.clone(), base.clone());
        tokio::spawn(async move { get(&client, format!("{base}/api/inbox/%2B12015550177/otp?wait=5s")).await })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    client
        .post(format!("{base}/sms"))
        .json(&json!({ "to": "+1 (201) 555-0177", "body": "Your login code: 4321" }))
        .send()
        .await
        .unwrap();
    let (status, body) = waiter.await.unwrap();
    assert_eq!(status, 200);
    assert_eq!(body["code"], "4321");
    assert!(body["waited_ms"].as_u64().unwrap() >= 100);

    // Already read: the next wait times out.
    let (status, body) = get(&client, format!("{base}/api/inbox/+12015550177/otp?wait=300ms")).await;
    assert_eq!(status, 404);
    assert_eq!(body["error"], "timeout");
}

async fn smtp_send(addr: std::net::SocketAddr, script: &[&str]) -> Vec<String> {
    let stream = TcpStream::connect(addr).await.unwrap();
    let (r, mut w) = stream.into_split();
    let mut r = BufReader::new(r);
    let mut replies = Vec::new();
    let mut line = String::new();
    let mut read_reply = async |r: &mut BufReader<_>| {
        // Multi-line replies use "250-" continuation lines.
        let mut out = String::new();
        loop {
            line.clear();
            r.read_line(&mut line).await.unwrap();
            out.push_str(&line);
            if line.len() < 4 || line.as_bytes()[3] != b'-' {
                return out;
            }
        }
    };
    replies.push(read_reply(&mut r).await);
    for cmd in script {
        w.write_all(cmd.as_bytes()).await.unwrap();
        replies.push(read_reply(&mut r).await);
    }
    replies
}

#[tokio::test]
async fn smtp_html_email_to_run_identity() {
    let (server, client, base) = boot(StoreConfig::default()).await;
    let run: Value = client.post(format!("{base}/api/runs")).json(&json!({ "count": 2 })).send().await.unwrap().json().await.unwrap();
    let email1 = run["identities"][0]["email"].as_str().unwrap().to_string();
    let email2 = run["identities"][1]["email"].as_str().unwrap().to_string();
    let run_id = run["id"].as_str().unwrap();

    let data = format!(
        "From: Acme <no-reply@acme.test>\r\nTo: {email1}\r\nSubject: Verify your email\r\n\
         MIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
         <html><body><p>Welcome to Acme 2026</p><p>Your verification code is <b>778899</b></p>\r\n\
         ..<a href=\"https://acme.test/verify?t=abc&amp;u=1\">Verify</a></body></html>\r\n.\r\n"
    );
    let replies = smtp_send(
        server.smtp_addr,
        &[
            "EHLO app.local\r\n",
            "AUTH LOGIN\r\n",
            "dXNlcg==\r\n",
            "cGFzcw==\r\n",
            "MAIL FROM:<no-reply@acme.test>\r\n",
            &format!("RCPT TO:<{}>\r\n", email1.to_uppercase()),
            &format!("RCPT TO:<{email2}>\r\n"),
            "DATA\r\n",
            &data,
            "QUIT\r\n",
        ],
    )
    .await;
    assert!(replies[0].starts_with("220"));
    assert!(replies[1].contains("AUTH PLAIN LOGIN"));
    assert!(replies[4].starts_with("235"), "{replies:?}");
    assert!(replies[9].starts_with("250"), "{replies:?}");

    let (status, body) = get(&client, format!("{base}/api/runs/{run_id}/identities/1/otp?channel=email&wait=2s")).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["code"], "778899");
    assert_eq!(body["message"]["subject"], "Verify your email");
    assert_eq!(body["message"]["from"], "no-reply@acme.test");
    assert_eq!(body["links"][0], "https://acme.test/verify?t=abc&u=1");

    // BCC-style second envelope recipient got its own copy.
    let (status, body) = get(&client, format!("{base}/api/runs/{run_id}/identities/2/otp?wait=2s")).await;
    assert_eq!(status, 200);
    assert_eq!(body["code"], "778899");
}

#[tokio::test]
async fn twilio_verify_flow() {
    let (_server, client, base) = boot(StoreConfig::default()).await;
    let start: Value = client
        .post(format!("{base}/v2/Services/VAtest/Verifications"))
        .form(&[("To", "+12015550150"), ("Channel", "sms")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(start["status"], "pending");

    // The test reads the code R-Guard generated, as it would from a real phone.
    let (_, otp) = get(&client, format!("{base}/api/inbox/+12015550150/otp?wait=2s")).await;
    let code = otp["code"].as_str().unwrap().to_string();
    assert_eq!(code.len(), 6);

    let check = |code: String| {
        let (client, base) = (client.clone(), base.clone());
        async move {
            let r = client
                .post(format!("{base}/v2/Services/VAtest/VerificationCheck"))
                .form(&[("To", "+12015550150"), ("Code", code.as_str())])
                .send()
                .await
                .unwrap();
            (r.status().as_u16(), r.json::<Value>().await.unwrap())
        }
    };
    let (s, wrong) = check("000000".into()).await;
    assert_eq!((s, wrong["status"].as_str()), (200, Some("pending")));
    let (s, ok) = check(code.clone()).await;
    assert_eq!((s, ok["status"].as_str(), ok["valid"].as_bool()), (200, Some("approved"), Some(true)));
    let (s, _) = check(code).await;
    assert_eq!(s, 404, "a used verification is gone");
}

#[tokio::test]
async fn other_providers() {
    let (server, client, base) = boot(StoreConfig::default()).await;
    let post_json = |path: &str, body: Value| client.post(format!("{base}{path}")).json(&body).send();

    let r = post_json("/sms/json", json!({ "api_key": "k", "api_secret": "s", "to": "12015550160", "from": "Acme", "text": "Code 1111" })).await.unwrap();
    assert_eq!(r.json::<Value>().await.unwrap()["messages"][0]["status"], "0");

    let r = post_json("/v1/messages", json!({ "message_type": "text", "channel": "sms", "to": "12015550161", "from": "Acme", "text": "Code 2222" })).await.unwrap();
    assert_eq!(r.status().as_u16(), 202);

    let r = post_json("/api/sms/send", json!({ "api_key": "k", "to": ["2348000000001", "2348000000002"], "from": "Acme", "sms": "Your pin is 3333", "type": "plain", "channel": "generic" })).await.unwrap();
    assert_eq!(r.json::<Value>().await.unwrap()["code"], "ok");

    let r = client
        .post(format!("{base}/version1/messaging"))
        .form(&[("username", "sandbox"), ("to", "+254711000001,+254711000002"), ("message", "OTP 4444")])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 201);

    let r = client
        .post(format!("{base}/"))
        .form(&[("Action", "Publish"), ("PhoneNumber", "+12015550162"), ("Message", "Your code is 5555")])
        .send()
        .await
        .unwrap();
    assert!(r.text().await.unwrap().contains("<PublishResult><MessageId>"));

    let r = post_json(
        "/v3/mail/send",
        json!({
            "personalizations": [{ "to": [{ "email": "a@rguard.test" }], "dynamic_template_data": { "otp": "666666", "name": "Ada" } }],
            "from": { "email": "no-reply@acme.test" },
            "template_id": "d-123",
        }),
    )
    .await
    .unwrap();
    assert_eq!(r.status().as_u16(), 202);

    let r = post_json("/emails", json!({ "from": "Acme <no-reply@acme.test>", "to": ["b@rguard.test"], "subject": "Login", "html": "<p>Code: <b>7777</b></p>" })).await.unwrap();
    assert!(r.json::<Value>().await.unwrap()["id"].is_string());

    for (addr, code) in [
        ("+12015550160", "1111"),
        ("+12015550161", "2222"),
        ("+2348000000001", "3333"),
        ("+2348000000002", "3333"),
        ("+254711000002", "4444"),
        ("+12015550162", "5555"),
        ("a@rguard.test", "666666"),
        ("b@rguard.test", "7777"),
    ] {
        let (status, body) = get(&client, format!("{base}/api/inbox/{addr}/otp")).await;
        assert_eq!((status, body["code"].as_str()), (200, Some(code)), "{addr}: {body}");
    }
    drop(server);
}

#[tokio::test]
async fn runs_and_messages_expire() {
    let store = StoreConfig {
        message_ttl: Duration::from_millis(200),
        run_ttl: Duration::from_millis(200),
        ..Default::default()
    };
    let (_server, client, base) = boot(store).await;
    let run: Value = client.post(format!("{base}/api/runs")).json(&json!({ "count": 5 })).send().await.unwrap().json().await.unwrap();
    let run_id = run["id"].as_str().unwrap();
    client.post(format!("{base}/sms")).json(&json!({ "to": "+12015550199", "body": "code 1234" })).send().await.unwrap();

    tokio::time::sleep(Duration::from_millis(600)).await;

    let (status, body) = get(&client, format!("{base}/api/runs/{run_id}")).await;
    assert_eq!((status, body["error"].as_str()), (410, Some("run_expired")));
    let (_, msgs) = get(&client, format!("{base}/api/messages")).await;
    assert_eq!(msgs["count"], 0);
    let (_, health) = get(&client, format!("{base}/health")).await;
    assert_eq!((health["runs"].as_u64(), health["inboxes"].as_u64()), (Some(0), Some(0)));
}

#[tokio::test]
async fn bad_requests() {
    let (_server, client, base) = boot(StoreConfig { max_run_size: 10, ..Default::default() }).await;
    let r = client.post(format!("{base}/api/runs")).json(&json!({ "count": 11 })).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let (s, _) = get(&client, format!("{base}/api/runs/nope")).await;
    assert_eq!(s, 404);
    let (s, b) = get(&client, format!("{base}/api/inbox/+1/otp?pattern=(")).await;
    assert_eq!((s, b["error"].as_str()), (400, Some("invalid_pattern")));
    let r = client.post(format!("{base}/2010-04-01/Accounts/AC1/Messages.json")).form(&[("Body", "hi")]).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 400);
    assert_eq!(r.json::<Value>().await.unwrap()["code"], 21604);
}
