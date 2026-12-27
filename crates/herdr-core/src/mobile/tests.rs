use super::*;

#[tokio::test]
async fn phones_on_tailscale_opt_in() {
    let to = "100.64.1.3 22";
    let hello = |ssh: String| serde_json::json!({ "mobile_ssh": ssh });
    let dir = crate::test_tmp().join(crate::platform::random_hex());
    std::fs::create_dir(&dir).unwrap();
    let file = dir.join("config.toml");
    let joined = async |config: Option<&str>, hello| {
        if let Some(text) = config {
            std::fs::write(&file, text).unwrap();
        }
        let conn = Conn::default();
        join(crate::config::load(&file), &conn, &hello).await;
        conn.mobile.get().is_some()
    };
    for (ip, phone) in [
        ("100.64.0.0", true),
        ("100.127.255.255", true),
        ("100.128.0.0", false),
        ("192.168.1.2", false),
        ("fd7a::1", false),
    ] {
        assert_eq!(joined(None, hello(format!("{ip} 1234 {to}"))).await, phone, "{ip}");
    }
    let phone = hello(format!("100.64.1.2 1234 {to}"));
    for bad in ["", "100.64.1.2", "100.64.1.2 1234 192.168.1.3 22"] {
        assert!(!joined(None, hello(bad.into())).await, "{bad}");
    }
    let mut core = phone.clone();
    core["core"] = "other machine".into();
    assert!(!joined(None, core).await);
    // A config with a mistake in it may say so too.
    for (text, on) in
        [("mobile = true", true), ("mobile = false", false), ("mobile = false\nnotes = 3", false), ("mobile = ", false)]
    {
        assert_eq!(joined(Some(text), phone.clone()).await, on, "{text}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn transforms_chunked_upload_and_high_byte_placeholders_at_every_split() {
    let source = "\x1b_Ga=T,i=16777218,U=1,c=2,r=1,f=100,m=1;AAAA\x1b\\\x1b_Gm=0;BBBB\x1b\\\x1b[38:2:0:0:2m\u{10eeee}\u{305}\u{305}\u{30d}\u{10eeee}\u{305}\u{30d}\u{30d}\r\n";
    let expected = "\x1b_Ga=t,i=16777218,f=100,m=1;AAAA\x1b\\\x1b_Gm=0;BBBB\x1b\\\x1b[38:2:0:0:2m\x1b_Ga=p,i=16777218,c=2,r=1,C=1,q=2;\x1b\\  \r\n";
    for n in 1..source.len() {
        let mut filter = Filter::default();
        let got: Vec<u8> = source.as_bytes().chunks(n).flat_map(|s| filter.output(s)).collect();
        assert_eq!(got, expected.as_bytes(), "chunk size {n}");
    }
}

#[test]
fn separate_placement_and_unrelated_bytes() {
    let mut filter = Filter::default();
    let raw = b"\xff\x1b[H\x1b_Ga=T,f=100;AAAA\x1b\\\x1b_Ga=t,i=1;AAAA\x1b\\";
    assert_eq!(filter.output(raw), raw);
    let first = "\x1b_Ga=p,i=1,c=51,r=8,U=1;\x1b\\\x1b[38;2;0;0;1m\u{10eeee}\u{305}\u{305}";
    assert_eq!(filter.output(first.as_bytes()), b"\x1b[38;2;0;0;1m\x1b_Ga=p,i=1,c=51,r=8,C=1,q=2;\x1b\\ ");
}

#[test]
fn replay_keeps_complete_inline_chunks_and_forgets_deleted_uploads() {
    let mut cache = Cache::default();
    let mut filter = Filter::default();
    let upload = b"\x1b_Ga=t,i=1,f=100,m=1;AAAA\x1b\\\x1b_Gm=0;BBBB\x1b\\\x1b_Ga=p,U=1,i=1,c=1,r=1;\x1b\\";
    for byte in upload.chunks(1) {
        cache.observe(byte);
    }
    cache.seed(&mut filter);
    let first = "\x1b[38;2;0;0;1m\u{10eeee}\u{305}\u{305}";
    let output = String::from_utf8(filter.output(first.as_bytes())).unwrap();
    assert!(output.contains("m=1;AAAA") && output.contains("m=0;BBBB") && output.contains("a=p,i=1"));
    assert!(!String::from_utf8(filter.output(first.as_bytes())).unwrap().contains("AAAA"));
    cache.observe(b"\x1b_Ga=d,d=i,i=1;\x1b\\");
    let mut filter = Filter::default();
    cache.seed(&mut filter);
    assert_eq!(filter.output(first.as_bytes()), first.as_bytes());
}

#[test]
fn an_image_the_phone_lost_asks_for_a_repaint() {
    let place = b"\x1b_Ga=p,U=1,i=1,c=1,r=1;\x1b\\";
    let cell = "\x1b[38;2;0;0;1m\u{10eeee}\u{305}\u{305}".as_bytes();
    let screen = ghostty_vt::Terminal::new(10, 2, 0);
    for lost in [&b"\x1b[2J"[..], place] {
        let mut filter = Some(Box::<Filter>::default());
        for harmless in [&place[..], b"\x1b[2J", cell, b"\x1b[K text", cell] {
            assert!(!live(&mut filter, &screen, None, harmless).1);
        }
        assert!(live(&mut filter, &screen, None, lost).1);
        // The repaint starts over.
        paint(&mut filter, &screen, None, None, b"\x1b[2J");
        assert!(!live(&mut filter, &screen, None, lost).1);
    }
}

#[test]
fn an_image_replaced_during_a_repaint_comes_back() {
    let old = b"\x1b_Ga=t,i=1,f=100;AAAA\x1b\\\x1b_Ga=p,U=1,i=1,c=1,r=1;\x1b\\";
    let cell = "\x1b[38;2;0;0;1m\u{10eeee}\u{305}\u{305} ".as_bytes();
    let mut relay = crate::relay::Relay::default();
    relay.images.observe(old);
    relay.images.observe(b"\x1b_Ga=t,i=1,f=100,m=1;BBBB\x1b\\");
    let screen = ghostty_vt::Terminal::new(10, 2, 0);
    let mut filter = Some(Box::<Filter>::default());
    let shows = |filter: &mut _, relay: &_, image: &str| {
        let out = String::from_utf8(paint(filter, &screen, Some(relay), None, cell).into_owned()).unwrap();
        out.contains(image) && out.contains("a=p,i=1")
    };
    assert!(shows(&mut filter, &relay, "AAAA"));
    relay.images.observe(b"\x1b_Gm=0;CCCC\x1b\\");
    assert!(shows(&mut filter, &relay, "CCCC"));
    // Not even the old one: the placeholders wait for their image.
    paint(&mut filter, &screen, None, None, cell);
    assert!(live(&mut filter, &screen, None, b"\x1b_Ga=p,U=1,i=1,c=1,r=1;\x1b\\").1);
}

#[test]
fn only_the_files_of_agents_are_linked() {
    let mut terminal: crate::terminals::Terminal = serde_json::from_value(serde_json::json!({
        "address": "t1", "name": null, "labels": {}, "argv": ["sh"], "cwd": "/a", "last_cwd": "/b", "state": "live",
        "pid": null, "exit_code": null, "signal": null, "reason": null, "created_ms": 0, "finished_ms": null,
        "screen": "exact", "cols": 80, "rows": 24
    }))
    .unwrap();
    assert_eq!(folders(&terminal), None);
    terminal.status =
        Some(serde_json::from_value(serde_json::json!({ "state": "idle", "app": "claude-code" })).unwrap());
    assert_eq!(folders(&terminal), Some(["/b", "/a"]));
}
