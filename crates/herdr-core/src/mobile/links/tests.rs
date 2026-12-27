use super::*;

#[test]
fn finds_absolute_paths() {
    let paths = |text: &str| absolute(text).map(|(start, end)| text[start..end].to_owned()).collect::<Vec<_>>();
    assert_eq!(paths("see /tmp/a.png"), ["/tmp/a.png"]);
    assert_eq!(paths("/r/報告.docx，/r/a (1).pptx and `~/a b.xlsx`"), ["/r/報告.docx", "/r/a (1).pptx", "~/a b.xlsx"]);
    assert_eq!(paths("寫到/tmp/v1.2 final.pdf裡面。"), ["/tmp/v1.2 final.pdf"]);
    // Below, but not on into the next path.
    assert_eq!(paths("/tmp/v1.2/報告/a.txt:3"), ["/tmp/v1.2/報告/a.txt"]);
    assert_eq!(paths("/tmp/a.png和/tmp/b/c.pdf"), ["/tmp/a.png", "/tmp/b/c.pdf"]);
    assert_eq!(paths("/tmp/x and /tmp/b/c.pdf"), ["/tmp/b/c.pdf"]);
    for bad in [
        "/tmp/../a.png",
        "/tmp/.env",
        "/tmp/.git/a.txt",
        "/tmp//a.txt",
        "/tmp/nested and docs/a.txt",
        "/tmp/a.sh",
        "/tmp/a.md.bak",
        "file:///tmp/a.png",
        "https://host/tmp/a.png",
        "docs/tmp/a.png",
        "…/tmp/a.png",
        "${DIR}/tmp/a.png",
        "/review the plan in a.md",
        "this / that.md",
    ] {
        assert!(paths(bad).is_empty(), "{bad}");
    }
}

#[tokio::test]
async fn only_valid_tickets_return_bytes() {
    let dir = crate::test_tmp().join(crate::platform::random_hex());
    std::fs::create_dir(&dir).unwrap();
    let file = dir.join("example file.png");
    std::fs::write(&file, b"\x89PNG\x00\xff").unwrap();
    let local = Ipv4Addr::LOCALHOST;
    let links = Links::listen(local, local).await.unwrap();
    let root = dir.to_str().unwrap();
    let embed =
        |out: &str, screen: &str| String::from_utf8(links.embed(out.into(), screen, 80, &[root], &mut false)).unwrap();
    let url = links.url(&[format!("{root}/example file.png")]).unwrap();
    let link = |shown: &str| format!("\x1b]8;;{url}\x1b\\{shown}\x1b]8;;\x1b\\");
    let path = format!("{root}/example file.png");
    // The text stays as it was, wherever the path is in it.
    assert_eq!(embed(&format!("見 {path} 和\r\n"), ""), format!("見 {} 和\r\n", link(&path)));
    assert_eq!(embed("no path", ""), "no path");
    // A repaint breaks a wrapped path into rows, and colors may change inside it.
    let (a, b) = path.split_at(root.len() + 4);
    let wrapped = format!("{a}\x1b[0m\r\n\x1b[34m{b}");
    assert_eq!(embed(&wrapped, &path), link(&wrapped));
    // Live output has no repaint's text to go by: a sequence ends in a letter, not a word.
    for before in ["\x1b[3;1H", "\x1b[0m", "\x1b[2K\x1b[3G"] {
        assert_eq!(embed(&format!("{before}{path}"), ""), format!("{before}{}", link(&path)));
    }
    // One read of the program's output can end inside a path, even inside a character.
    for (path, whole) in [(path.as_str(), true), (&format!("{root}/報告.pdf"), true), (&format!("{root}/a.exe"), false)]
    {
        let out = format!("\x1b[2;3H{path} ");
        for at in 7..out.len() - 1 {
            let mut line = Vec::new();
            assert!(!Links::split(&mut line, &out.as_bytes()[..at]));
            assert_eq!(Links::split(&mut line, &out.as_bytes()[at..]), whole, "{path} at {at}");
            assert!(!Links::split(&mut line, b"\x1b[H more"));
        }
    }
    // An agent breaks a long path itself, at the edge or after a slash, and indents the rest.
    let long = format!("{root}/deep/report.pdf");
    for cut in [root.len() - 3, root.len() + 1, root.len() + 6, long.len() - 2] {
        let (a, b) = long.split_at(cut);
        let cols = 2 + cut as u16;
        let to = |paint: &str, screen: &str| {
            String::from_utf8(links.embed(paint.into(), screen, cols, &[], &mut false)).unwrap()
        };
        let url = links.url(&files(&long, &[]).into_iter().chain(files(b, &[])).collect::<Vec<_>>()).unwrap();
        let rows = format!("{a}\x1b[0m \r\n\x1b[1m  {b}");
        let linked = format!("* \x1b]8;;{url}\x1b\\{rows}\x1b]8;;\x1b\\\r\nend");
        assert_eq!(to(&format!("* {rows}\r\nend"), &format!("* {a}\n  {b}\nend")), linked, "{cut}");
        // Live output has no rows to see: it asks for a repaint, whatever moves the cursor.
        let mut screen = ghostty_vt::Terminal::new(cols, 9, 0);
        let live = format!("* {a}\r\x1b[1B\x1b[2C{b}");
        screen.write(live.as_bytes());
        assert!(Links::broken(&HashSet::new(), live.as_bytes(), &screen), "{cut}");
        // Once linked, it asks again when it is drawn again, but not for a letter it happens to share.
        let linked = Links::wrapped(&screen);
        assert!(Links::broken(&linked, live.as_bytes(), &screen), "{cut}");
        assert!(!Links::broken(&linked, b"\x1b[9Hof other/text. pdf f", &screen));
    }
    // A short row ends there, and a path in the next row is its own.
    assert!(super::wrapped(&format!("{root}/deep\nreport.pdf"), 200).is_empty());
    assert!(super::wrapped(&format!("{root}/a.pdf\nb.pdf"), 1).is_empty());
    // After a full row it may be either: the link opens the one that is there.
    assert_eq!(super::wrapped("/x/deep\n/x/a.pdf", 7), [("/x/deep/x/a.pdf".to_owned(), "/x/a.pdf".to_owned())]);
    // Text that wraps between words is not one path.
    assert!(super::wrapped("see the\nreport.pdf", 7).is_empty());
    assert_eq!(super::wrapped("see docs/a-\n  b.pdf", 11), [("docs/a-b.pdf".into(), "b.pdf".into())]);
    // A relative path is one in the folder the program works in.
    let shown = |text: &str| -> Vec<String> {
        mentions(text).into_iter().map(|(start, end)| text[start..end].to_owned()).collect()
    };
    assert_eq!(shown("wrote ./docs/a.md:12, `b.pdf` and x.rs"), ["./docs/a.md", "b.pdf"]);
    assert_eq!(shown("已產生報告/a.png和b.pdf。"), ["已產生報告/a.png", "和b.pdf"]);
    assert!(shown("https://host/a.pdf v1.2 a.pdf.bak").is_empty());
    let files = |shown: &str| files(shown, &["/r/.work/a", "/b"]);
    assert_eq!(files("./docs/a.md"), ["/r/.work/a/docs/a.md", "/b/docs/a.md"]);
    assert_eq!(files("../a.md"), ["/r/.work/a/../a.md", "/b/../a.md"]);
    assert_eq!(files("見a.md"), ["/r/.work/a/見a.md", "/b/見a.md", "/r/.work/a/a.md", "/b/a.md"]);
    assert_eq!(files("見/etc/a.md")[2..], ["/etc/a.md"]);
    assert_eq!(files("/etc/a.md"), ["/etc/a.md"]);
    assert_eq!(files("~/a.md"), [format!("{}/a.md", std::env::var("HOME").unwrap_or_default())]);
    for bad in [".git/a.md", "x/../.env/a.md", "/etc/.x/a.md", "~/.x/a.md", "//host/a.md"] {
        assert!(files(bad).is_empty(), "{bad}");
    }
    // Titles and other links carry paths that are not on screen.
    let title = format!("\x1b]0;{path}\x07");
    assert_eq!(embed(&format!("{title}{path}"), ""), format!("{title}{}", link(&path)));
    // A program's own link opens on this machine only: the same text gets the phone's URL.
    let folder = dir.file_name().unwrap().to_str().unwrap();
    let own = |uri: &str| format!("\x1b]8;id=a;{uri}\x07{folder}/example \x1b[1mfile.png\x1b]8;;\x07");
    let local = own(&format!("file://{}", path.replace(' ', "%20")));
    let trusted = links.url(&linked_files(&path)).unwrap();
    assert_eq!(embed(&local, ""), own("").replace("\x1b]8;id=a;\x07", &format!("\x1b]8;;{trusted}\x1b\\")));
    let elsewhere = own("file://other-machine/etc/example%20file.png");
    assert_eq!(embed(&elsewhere, ""), elsewhere);
    for remote in ["file:////host/a.md", "file:///%5Chost/a.md", "file:///%5c%5chost/a.md", "file:///%3F%3F/UNC/a.md"] {
        assert_eq!(file_link(remote), None, "{remote}");
    }
    // A repaint has lost that link, whatever its text, but the screen has not.
    let mut screen = ghostty_vt::Terminal::new(20, 3, 0);
    screen.write(format!("\r\n\x1b]8;;file://{}\x07報告\x1b]8;;\x07 報告", path.replace(' ', "%20")).as_bytes());
    let again = String::from_utf8(links.own(&screen.links())).unwrap();
    assert!(again.contains(&format!("\x1b]8;;{trusted}\x1b\\\x1b[2;1H")), "{again:?}");
    assert_eq!(again.matches("報告").count(), 1);
    assert!(links.own(&[("https://host/a.md".into(), vec![]), ("file:///x/a.rs".into(), vec![])]).is_empty());
    // Another path that ends the same is not that file; its last word may be one of its own.
    let other = format!("other/{folder}/example file.png");
    assert!(!embed(&other, "").contains(&url));
    let key = url.rsplit('/').next().unwrap();
    async fn fetch(addr: SocketAddr, key: &str) -> Vec<u8> {
        let mut client = TcpStream::connect(addr).await.unwrap();
        client.write_all(format!("GET /{key} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes()).await.unwrap();
        let mut bytes = vec![];
        client.read_to_end(&mut bytes).await.unwrap();
        bytes
    }
    let got = fetch(links.addr, key).await;
    assert!(got.ends_with(b"\x89PNG\x00\xff"));
    // The URL has no name, so a download needs one to open in the right app.
    assert!(String::from_utf8_lossy(&got).contains("filename*=UTF-8''example%20file.png\r\n"));
    assert!(fetch(links.addr, "example.png").await.starts_with(b"HTTP/1.1 404"));
    // The program's own links open a shared format in any folder, at the place in it they name.
    let far = dir.with_extension("far");
    std::fs::create_dir_all(far.join(".plans")).unwrap();
    std::fs::write(far.join(".plans/plan.md"), "plan").unwrap();
    let own = |name: &str| format!("\x1b]8;;file://{}/{name}\x1b\\it\x1b]8;;\x1b\\", far.display());
    for name in [".plans/plan.md", ".plans/plan.md#L4", ".plans/plan.md:4:2"] {
        let out = embed(&own(name), "");
        let key = out.split_once("\x1b\\").unwrap().0.rsplit('/').next().unwrap().to_owned();
        let got = String::from_utf8_lossy(&fetch(links.addr, &key).await).into_owned();
        assert!(got.starts_with("HTTP/1.1 200") && got.ends_with("plan"), "{name}: {got}");
    }
    for other in ["main.rs", "main.rs#L4", "page.html", "id_ed25519"] {
        assert_eq!(embed(&own(other), ""), own(other));
    }
    // Not even by a name that looks like one.
    #[cfg(unix)]
    {
        std::fs::write(far.join("key"), "secret").unwrap();
        std::os::unix::fs::symlink(far.join("key"), far.join("key.md")).unwrap();
        assert!(read(far.join("key.md").to_str().unwrap()).is_none());
        // A symlink's file goes out as what it is.
        std::fs::write(far.join("real.pdf"), "pdf").unwrap();
        std::os::unix::fs::symlink(far.join("real.pdf"), far.join("latest.md")).unwrap();
        assert_eq!(read(far.join("latest.md").to_str().unwrap()), Some((b"pdf".to_vec(), "real.pdf".to_owned())));
        // More `..` than there are folders end at the root.
        let up = format!("{}{}", "../".repeat(40), &far.join("real.pdf").to_str().unwrap()[1..]);
        assert!(read(&super::files(&up, &["/tmp"])[0]).is_some());
    }
    std::fs::remove_dir_all(far).unwrap();
    // A path in plain text opens in any folder too, through symlinks, but not a hidden one.
    #[cfg(unix)]
    {
        let other = dir.with_extension("b");
        std::fs::create_dir_all(other.join("docs/v1.2")).unwrap();
        std::fs::create_dir_all(other.join(".git")).unwrap();
        for name in ["docs/v1.2/a.txt", ".git/a.txt"] {
            std::fs::write(other.join(name), name).unwrap();
        }
        std::os::unix::fs::symlink(&dir, other.join("link")).unwrap();
        let open = async |name: &str| {
            let out = embed(&format!("{}/{name}", other.display()), "");
            let key = out.split_once("\x1b\\")?.0.rsplit('/').next()?.to_owned();
            Some(String::from_utf8_lossy(&fetch(links.addr, &key).await).into_owned())
        };
        let got = open("docs/v1.2/a.txt").await.unwrap();
        assert!(got.ends_with("docs/v1.2/a.txt") && got.contains("filename*=UTF-8''a.txt\r\n"));
        assert_eq!(open(".git/a.txt").await, None);
        assert!(open("link/example file.png").await.unwrap().starts_with("HTTP/1.1 200"));
        assert!(open("docs/none.txt").await.unwrap().starts_with("HTTP/1.1 404"));
        std::fs::remove_dir_all(other).unwrap();
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn links_of_the_program_and_unfinished_text_stay_whole() {
    // Only an OSC ends at a BEL.
    assert_eq!(plain_text(b"\x1bPa\x07/r/a.md\x1b\\x"), "\nx");
    assert_eq!(plain_text(b"\x1b]0;a\x07x\xff\xe5\xa0"), "\nx\x1a\x1a\x1a");
}

#[tokio::test]
async fn a_link_of_the_program_goes_on_in_the_next_output() {
    let links = Links::listen(Ipv4Addr::LOCALHOST, Ipv4Addr::LOCALHOST).await.unwrap();
    let mut inside = false;
    let mut to = |out: &str| String::from_utf8(links.embed(out.into(), "", 0, &["/r"], &mut inside)).unwrap();
    assert_eq!(to("\x1b]8;;https://host/x\x1b\\see "), "\x1b]8;;https://host/x\x1b\\see ");
    assert_eq!(to("/r/a.md"), "/r/a.md");
    assert_eq!(to("\x1b]8;;\x1b\\"), "\x1b]8;;\x1b\\");
    assert!(to("/r/a.md").contains("http://"));
}

#[tokio::test]
async fn many_paths_take_no_time_and_link_the_last_ones() {
    let links = Links::listen(Ipv4Addr::LOCALHOST, Ipv4Addr::LOCALHOST).await.unwrap();
    let out: String = (0..5000).map(|i| format!("wrote /home/me/project/dir{i}/file{i}.md today\r\n")).collect();
    let start = std::time::Instant::now();
    let linked = String::from_utf8(links.embed(out.into(), "", 80, &[], &mut false)).unwrap();
    assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
    println!("5000 paths: {:?}", start.elapsed());
    assert_eq!(linked.matches("http://").count(), TICKETS);
    assert!(linked.ends_with("file4999.md\x1b]8;;\x1b\\ today\r\n"));
}

#[tokio::test]
async fn an_idle_connection_holds_up_nobody() {
    let dir = crate::test_tmp().join(crate::platform::random_hex());
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), "text").unwrap();
    let links = Links::listen(Ipv4Addr::LOCALHOST, Ipv4Addr::LOCALHOST).await.unwrap();
    let url = links.url(&[dir.join("a.txt").to_str().unwrap().into()]).unwrap();
    let key = url.rsplit('/').next().unwrap();
    let _idle = [TcpStream::connect(links.addr).await.unwrap(), TcpStream::connect(links.addr).await.unwrap()];
    for (verb, ends) in [("GET", "\r\n\r\ntext"), ("HEAD", "\r\n\r\n")] {
        let ask = async {
            let mut client = TcpStream::connect(links.addr).await.unwrap();
            client.write_all(format!("{verb} /{key} HTTP/1.1\r\n\r\n").as_bytes()).await.unwrap();
            let mut answer = String::new();
            client.read_to_string(&mut answer).await.unwrap();
            answer
        };
        let answer = tokio::time::timeout(Duration::from_secs(2), ask).await.expect("an answer at once");
        assert!(answer.starts_with("HTTP/1.1 200") && answer.contains("Content-Length: 4\r\n"), "{answer}");
        assert!(answer.ends_with(ends), "{answer}");
    }
    // Nothing more once the viewer is gone, whoever still holds the connection.
    links.close();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(TcpStream::connect(links.addr).await.is_err());
    std::fs::remove_dir_all(dir).unwrap();
}
