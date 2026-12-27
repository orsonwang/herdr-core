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

#[test]
fn image_ids_come_in_every_form_of_color() {
    for (sgr, translated) in [
        ("38;2;0;0;1", true),
        ("1;38;2;0;0;1;4:3", true),
        ("38:2:0:0:1", true),
        ("38:2::0:0:1", true),
        ("38:2:0:0:0:1", true),
        ("38;5;1", true),
        ("38:5:1", true),
        ("48;2;0;0;1", false),
        ("38;2;0;0;1;31", false),
    ] {
        let mut filter = Filter::default();
        let source = format!("\x1b_Ga=p,U=1,i=1,c=1,r=1;\x1b\\\x1b[{sgr}m\u{10eeee}\u{305}\u{305} ");
        let out = String::from_utf8(filter.output(source.as_bytes())).unwrap();
        assert_eq!(!out.contains('\u{10eeee}'), translated, "{sgr}");
    }
}

#[test]
fn an_image_id_with_a_high_byte_is_not_the_one_without() {
    let mut filter = Filter::default();
    let high = 1 | 2 << 24;
    let place = format!("\x1b_Ga=p,U=1,i=1,c=1,r=1;\x1b\\\x1b_Ga=p,U=1,i={high},c=1,r=1;\x1b\\");
    filter.output(place.as_bytes());
    let out = filter.output("\x1b[38;2;0;0;1m\u{10eeee}\u{305}\u{305}\u{30e} \u{10eeee}\u{305}\u{305} ".as_bytes());
    let out = String::from_utf8(out).unwrap();
    assert!(out.contains(&format!("a=p,i={high},")) && out.contains("a=p,i=1,"), "{out:?}");
    assert!(!out.contains('\u{30e}'));
}

#[test]
fn sequences_reach_the_links_whole() {
    for whole in ["\x1b]0;title /r/a.md\x07", "\x1b]8;;file:///r/a.md\x1b\\", "\x1bPq\x07/r/a.md\x1b\\"] {
        for at in 1..whole.len() {
            let mut filter = Filter::default();
            assert_eq!(filter.output(&whole.as_bytes()[..at]), b"", "{whole:?} at {at}");
            assert_eq!(filter.output(&whole.as_bytes()[at..]), whole.as_bytes(), "{whole:?} at {at}");
        }
    }
}

#[test]
fn the_cache_takes_every_form_of_upload_and_keeps_images_that_lost_their_place() {
    let place = "\x1b_Ga=p,U=1,i=1,c=1,r=1;\x1b\\";
    let cached = |sent: &str| {
        let mut cache = Cache::default();
        cache.observe(sent.as_bytes());
        let mut filter = Filter::default();
        cache.seed(&mut filter);
        filter.uploads.get(&1).map(|upload| String::from_utf8(upload.to_vec()).unwrap())
    };
    for end in ["\x1b_Gm=0;\x1b\\", "\x1b_Gi=1,m=0;BBBB\x1b\\"] {
        let upload = cached(&format!("\x1b_Ga=t,i=1,f=100,m=1;AAAA\x1b\\{end}{place}")).unwrap();
        assert!(upload.contains("m=1;AAAA") && upload.contains("m=0;"), "{upload:?}");
    }
    let image = "\x1b_Ga=T,U=1,i=1,c=1,r=1,f=100;AAAA\x1b\\";
    for (delete, again) in [("d=i,i=1", true), ("d=a", true), ("d=I,i=1", false), ("d=A", false)] {
        let deleted = format!("{image}\x1b_Ga=d,{delete};\x1b\\");
        assert_eq!(cached(&deleted), None, "{delete}");
        assert_eq!(cached(&format!("{deleted}{place}")).is_some(), again, "{delete}");
    }
}

#[tokio::test]
async fn an_unfinished_sequence_stays_last_in_a_repaint() {
    let conn = Arc::new(Conn::default());
    let home = Ipv4Addr::LOCALHOST;
    assert!(conn.mobile.set(links::Links::listen(home, home).await).is_ok());
    let mut filter = Filter::new(&conn);
    let mut screen = ghostty_vt::Terminal::new(40, 3, 0);
    screen.write(b"\x1b]8;;file:///r/a.md\x07it\x1b]8;;\x07 \x1b]0;tit");
    let mut whole = screen.paint(0);
    whole.extend(screen.continuation().unwrap());
    let out = paint(&mut filter, &screen, None, Some(["/", "/"]), &whole).into_owned();
    let (rest, _) = live(&mut filter, &screen, None, b"le\x07 text");
    let out = String::from_utf8([&out[..], &rest].concat()).unwrap();
    assert!(out.contains("http://"), "{out:?}");
    assert!(out.ends_with("\x1b]0;title\x07 text"), "{out:?}");
}
