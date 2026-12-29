//! Whole transfers with a real server, real files and both kinds of ways.
use sha2::{Digest, Sha256};
use std::net::SocketAddr;
use std::path::Path;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::watch;
use tokio::time::{sleep, timeout};
use wyrmdrop_client::{Do, Meet, Phase, Session, View, receive, send};
use wyrmdrop_core::code::Code;
use wyrmdrop_core::files::Selection;
use wyrmdrop_core::store::Existing;
use wyrmdrop_server::{Settings, mirror, router};

const WORD: &str = "nur-fuer-die-pruefung";
async fn server(code_life: u64) -> SocketAddr {
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = udp.local_addr().unwrap().port();
    tokio::spawn(mirror(udp));
    let set = Settings {
        access: WORD.into(),
        code_life: Duration::from_secs(code_life),
        mirror: Some(port),
        ..Settings::default()
    };
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    let app = router(set).into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(l, app).await });
    at
}
/// A wire that can be cut, slowed down and counts what comes to the receiver.
async fn cable(
    to: SocketAddr,
    delay: Duration,
) -> (SocketAddr, watch::Sender<bool>, watch::Receiver<u64>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    let (on, line) = watch::channel(true);
    let (count, counted) = watch::channel(0);
    tokio::spawn(async move {
        while let Ok((a, _)) = l.accept().await {
            let (mut line, count) = (line.clone(), count.clone());
            tokio::spawn(async move {
                if !*line.borrow() {
                    return;
                }
                let Ok(b) = TcpStream::connect(to).await else {
                    return;
                };
                let (mut ar, mut aw) = a.into_split();
                let (mut br, mut bw) = b.into_split();
                let down = async {
                    let mut b = vec![0; 256 << 10];
                    while let Ok(n @ 1..) = br.read(&mut b).await {
                        count.send_modify(|c| *c += n as u64);
                        sleep(delay).await;
                        if aw.write_all(&b[..n]).await.is_err() {
                            break;
                        }
                    }
                };
                tokio::select! {
                    _ = down => (),
                    _ = tokio::io::copy(&mut ar, &mut bw) => (),
                    _ = line.wait_for(|on| !on) => (),
                }
            });
        }
    });
    (at, on, counted)
}
fn meet(at: SocketAddr, name: &str, relay_only: bool) -> Meet {
    Meet {
        server: format!("http://{at}"),
        name: name.into(),
        relay_only,
    }
}
async fn until(s: &mut Session, f: impl Fn(&View) -> bool) -> View {
    let wait = s.view.wait_for(|v| f(v) || v.phase == Phase::Ended);
    let v = timeout(Duration::from_secs(150), wait)
        .await
        .expect("zu langsam")
        .unwrap()
        .clone();
    assert!(f(&v), "{:?} {}", v.phase, v.end);
    v
}
fn content(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| (i * 7 + i / 251) as u8 ^ seed).collect()
}
fn pick(p: &Path) -> Selection {
    let mut s = Selection::default();
    s.add(p, true).unwrap();
    s
}
/// Both devices up to the question to the receiver.
async fn paired(a: Meet, b: Meet, files: Selection) -> (Session, Session) {
    let mut s = send(a, WORD.into(), files);
    let code = until(&mut s, |v| v.code.is_some()).await.code.unwrap().0;
    let mut r = receive(b, code);
    let v = until(&mut s, |v| v.phase == Phase::Asking).await;
    assert_eq!(v.partner, "Mira");
    // Nothing is told before the sender agrees.
    sleep(Duration::from_millis(150)).await;
    assert!(r.view.borrow().manifest.entries.is_empty());
    s.act.send(Do::Approve).await.unwrap();
    let v = until(&mut r, |v| v.phase == Phase::Asking).await;
    assert_eq!(v.partner, "Bragi");
    (s, r)
}
fn accept(folder: &Path) -> Do {
    Do::Accept {
        folder: folder.into(),
        existing: Existing::KeepBoth,
        skip: vec![],
    }
}
fn sum(p: &Path) -> String {
    hex::encode(Sha256::digest(std::fs::read(p).unwrap()))
}
async fn whole(relay_only: bool) {
    let at = server(60).await;
    let (from, to) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let top = from.path().join("Größe & Ähnliches");
    std::fs::create_dir_all(top.join("tief/leer")).unwrap();
    std::fs::write(top.join("groß.bin"), content(30_000_123, 1)).unwrap();
    std::fs::write(top.join("nichts"), "").unwrap();
    for i in 0..200 {
        std::fs::write(top.join(format!("tief/{i}.txt")), content(i * 31, i as u8)).unwrap();
    }
    let files = pick(&top);
    let (mut s, mut r) = paired(
        meet(at, "Bragi", relay_only),
        meet(at, "Mira", false),
        files,
    )
    .await;
    assert_eq!(std::fs::read_dir(to.path()).unwrap().count(), 0);
    let began = Instant::now();
    r.act.send(accept(to.path())).await.unwrap();
    let v = until(&mut r, |v| v.phase == Phase::Moving).await;
    assert_eq!(v.direct, Some(!relay_only));
    let v = until(&mut r, |v| v.phase == Phase::Done).await;
    assert_eq!((v.done, v.saved, v.left_out), (v.manifest.total(), 202, 0));
    let w = until(&mut s, |v| v.phase == Phase::Done).await;
    assert_eq!((w.done, w.saved), (v.done, 202));
    println!("relay {relay_only}: {:?}", began.elapsed());
    let there = to.path().join("Größe & Ähnliches");
    assert_eq!(v.place.as_deref(), Some(&*there));
    for f in ["groß.bin", "nichts", "tief/7.txt", "tief/199.txt"] {
        assert_eq!(sum(&top.join(f)), sum(&there.join(f)), "{f}");
    }
    assert!(there.join("tief/leer").is_dir());
    // No parts are left.
    assert_eq!(std::fs::read_dir(to.path()).unwrap().count(), 1);
}
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_goes_directly() {
    whole(false).await
}
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_goes_over_the_server() {
    whole(true).await
}
#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_code_ends_it_for_both() {
    let at = server(60).await;
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("geheim.txt"), "x").unwrap();
    let mut s = send(
        meet(at, "Bragi", false),
        WORD.into(),
        pick(&d.path().join("geheim.txt")),
    );
    let code = until(&mut s, |v| v.code.is_some()).await.code.unwrap().0;
    let wrong = loop {
        let c = Code::new(code.place).unwrap();
        if c != code {
            break c;
        }
    };
    let mut r = receive(meet(at, "Loki", false), wrong);
    let v = r
        .view
        .wait_for(|v| v.phase == Phase::Ended)
        .await
        .unwrap()
        .clone();
    assert!(v.end.starts_with("Der Code stimmt nicht"), "{}", v.end);
    assert!(v.manifest.entries.is_empty() && v.partner.is_empty());
    let v = s
        .view
        .wait_for(|v| v.phase == Phase::Ended)
        .await
        .unwrap()
        .clone();
    assert!(v.end.contains("falschen Code"), "{}", v.end);
    // The right one does not help any more either.
    let mut r = receive(meet(at, "Loki", false), code);
    let v = r
        .view
        .wait_for(|v| v.phase == Phase::Ended)
        .await
        .unwrap()
        .clone();
    assert_eq!(v.end, "Der Code ist falsch oder abgelaufen");
}
#[tokio::test(flavor = "multi_thread")]
async fn a_code_has_one_winner_and_a_short_life() {
    let at = server(2).await;
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("a"), "x").unwrap();
    let mut s = send(
        meet(at, "Bragi", false),
        WORD.into(),
        pick(&d.path().join("a")),
    );
    let code = until(&mut s, |v| v.code.is_some()).await.code.unwrap().0;
    let all: Vec<_> = (0..4)
        .map(|_| receive(meet(at, "Mira", false), code.clone()))
        .collect();
    until(&mut s, |v| v.phase == Phase::Asking).await;
    sleep(Duration::from_millis(300)).await;
    let in_it = |r: &&Session| r.view.borrow().phase != Phase::Ended;
    assert_eq!(all.iter().filter(in_it).count(), 1);
    let mut s = send(
        meet(at, "Bragi", false),
        WORD.into(),
        pick(&d.path().join("a")),
    );
    let v = s
        .view
        .wait_for(|v| v.phase == Phase::Ended)
        .await
        .unwrap()
        .clone();
    assert_eq!(v.end, "Der Code ist abgelaufen");
    let mut s = send(
        meet(at, "Bragi", false),
        "falsch".into(),
        pick(&d.path().join("a")),
    );
    let v = s
        .view
        .wait_for(|v| v.phase == Phase::Ended)
        .await
        .unwrap()
        .clone();
    assert_eq!(v.end, "Das Kennwort des Servers stimmt nicht");
}
#[tokio::test(flavor = "multi_thread")]
async fn a_cut_line_and_a_new_start_go_on_where_it_was() {
    let at = server(60).await;
    let (from, to) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let f = from.path().join("groß.bin");
    let size = 40_000_000;
    std::fs::write(&f, content(size, 3)).unwrap();
    let (slow, line, came) = cable(at, Duration::from_millis(12)).await;
    let (_s, mut r) = paired(meet(at, "Bragi", true), meet(slow, "Mira", true), pick(&f)).await;
    r.act.send(accept(to.path())).await.unwrap();
    until(&mut r, |v| v.done > 8_000_000).await;
    // The wire is cut and comes back.
    line.send_replace(false);
    until(&mut r, |v| v.direct.is_none()).await;
    sleep(Duration::from_millis(300)).await;
    line.send_replace(true);
    let v = until(&mut r, |v| v.direct.is_some() && v.done > 14_000_000).await;
    assert!(v.done >= 8_000_000);
    // Both programs end and start again with a new code.
    drop((_s, r));
    sleep(Duration::from_millis(500)).await;
    assert!(!to.path().join("groß.bin").exists());
    let before = *came.borrow();
    let (mut s, mut r) = paired(meet(at, "Bragi", true), meet(slow, "Mira", true), pick(&f)).await;
    r.act.send(accept(to.path())).await.unwrap();
    until(&mut r, |v| v.phase == Phase::Done).await;
    until(&mut s, |v| v.phase == Phase::Done).await;
    let again = *came.borrow() - before;
    println!("nach dem Neustart noch {again} von {size}");
    assert!(again < size as u64 - 13_000_000, "{again}");
    assert_eq!(sum(&f), sum(&to.path().join("groß.bin")));
    assert_eq!(std::fs::read_dir(to.path()).unwrap().count(), 1);
}
#[tokio::test(flavor = "multi_thread")]
async fn pausing_and_ending_work_from_both_sides() {
    let at = server(60).await;
    let (from, to) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let f = from.path().join("a.bin");
    std::fs::write(&f, content(60_000_000, 4)).unwrap();
    let (slow, _line, _) = cable(at, Duration::from_millis(12)).await;
    let (mut s, mut r) = paired(meet(at, "Bragi", true), meet(slow, "Mira", true), pick(&f)).await;
    r.act.send(accept(to.path())).await.unwrap();
    until(&mut r, |v| v.done > 2_000_000).await;
    r.act.send(Do::Pause(true)).await.unwrap();
    until(&mut s, |v| v.paused.1).await;
    // What is on its way still arrives, on slow computers for longer.
    let mut still = 0;
    for _ in 0..20 {
        sleep(Duration::from_millis(900)).await;
        let now = r.view.borrow().done;
        if std::mem::replace(&mut still, now) == now {
            break;
        }
    }
    sleep(Duration::from_millis(500)).await;
    assert!(
        r.view.borrow().done == still && still < 40_000_000,
        "{still}"
    );
    r.act.send(Do::Pause(false)).await.unwrap();
    until(&mut r, |v| v.done > still).await;
    let since = Instant::now();
    s.act.send(Do::End).await.unwrap();
    let v = r
        .view
        .wait_for(|v| v.phase == Phase::Ended)
        .await
        .unwrap()
        .clone();
    assert!(v.end.starts_with("Die Gegenstelle hat"), "{}", v.end);
    assert!(
        since.elapsed() < Duration::from_secs(4),
        "{:?}",
        since.elapsed()
    );
    assert!(!to.path().join("a.bin").exists());
}
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_changes_stays_out() {
    let at = server(60).await;
    let (from, to) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let top = from.path().join("x");
    std::fs::create_dir(&top).unwrap();
    std::fs::write(top.join("a"), "alt").unwrap();
    std::fs::write(top.join("b"), "bleibt").unwrap();
    let (mut s, mut r) = paired(
        meet(at, "Bragi", false),
        meet(at, "Mira", false),
        pick(&top),
    )
    .await;
    std::fs::write(top.join("a"), "ganz neu").unwrap();
    r.act.send(accept(to.path())).await.unwrap();
    let v = until(&mut r, |v| v.phase == Phase::Done).await;
    assert_eq!((v.saved, v.left_out), (1, 1));
    let v = until(&mut s, |v| v.phase == Phase::Done).await;
    assert_eq!((v.saved, v.left_out), (1, 1));
    assert!(!to.path().join("x/a").exists() && to.path().join("x/b").exists());
}
#[tokio::test(flavor = "multi_thread")]
async fn the_sender_can_go_slower() {
    let at = server(60).await;
    let (from, to) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let f = from.path().join("a.bin");
    std::fs::write(&f, content(6_000_000, 5)).unwrap();
    let (a, b) = (meet(at, "Bragi", false), meet(at, "Mira", false));
    let (s, mut r) = paired(a, b, pick(&f)).await;
    s.act.send(Do::Limit(2_000_000)).await.unwrap();
    let began = Instant::now();
    r.act.send(accept(to.path())).await.unwrap();
    until(&mut r, |v| v.phase == Phase::Done).await;
    let took = began.elapsed().as_secs_f32();
    // The limit holds everywhere. How close it gets is for fast computers only.
    let most = if std::env::var_os("CI").is_some() {
        30.
    } else {
        5.
    };
    assert!((2.7..most).contains(&took), "{took}");
    assert_eq!(sum(&f), sum(&to.path().join("a.bin")));
}
#[tokio::test(flavor = "multi_thread")]
async fn ten_thousand_small_files_arrive() {
    let at = server(60).await;
    let (from, to) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let top = from.path().join("viele");
    for d in 0..100 {
        let d = top.join(format!("ordner {d}"));
        std::fs::create_dir_all(&d).unwrap();
        for i in 0..100 {
            std::fs::write(d.join(format!("{i}.txt")), content(i * 5, i as u8)).unwrap();
        }
    }
    let (a, b) = (meet(at, "Bragi", false), meet(at, "Mira", false));
    let (_s, mut r) = paired(a, b, pick(&top)).await;
    let began = Instant::now();
    r.act.send(accept(to.path())).await.unwrap();
    let v = until(&mut r, |v| v.phase == Phase::Done).await;
    println!("10.000 Dateien in {:?}", began.elapsed());
    assert_eq!((v.saved, v.left_out), (10_000, 0));
    for (d, i) in [(0, 0), (42, 99), (99, 50)] {
        let name = format!("viele/ordner {d}/{i}.txt");
        assert_eq!(
            std::fs::read(to.path().join(name)).unwrap(),
            content(i * 5, i as u8)
        );
    }
}
/// `WYRMDROP_VOLL` is a folder with less than 30 MB left.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a small disk"]
async fn a_full_disk_says_so() {
    let at = server(60).await;
    let from = tempfile::tempdir().unwrap();
    let to = std::path::PathBuf::from(std::env::var("WYRMDROP_VOLL").unwrap());
    let f = from.path().join("a.bin");
    std::fs::write(&f, content(30_000_000, 6)).unwrap();
    let (a, b) = (meet(at, "Bragi", false), meet(at, "Mira", false));
    let (mut s, mut r) = paired(a, b, pick(&f)).await;
    r.act.send(accept(&to)).await.unwrap();
    for x in [&mut r, &mut s] {
        let end = x.view.wait_for(|v| v.phase == Phase::Ended);
        let v = timeout(Duration::from_secs(20), end)
            .await
            .unwrap()
            .unwrap()
            .clone();
        println!("Ende: {}", v.end);
    }
    assert!(!to.join("a.bin").exists());
}
#[cfg(target_os = "linux")]
fn memory(what: &str) -> u64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap();
    let l = s.lines().find(|l| l.starts_with(what)).unwrap();
    l.split_whitespace().nth(1).unwrap().parse::<u64>().unwrap() / 1024
}
/// Speed and memory of both sides and the server in one process.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "large, meant for release builds"]
async fn measured() {
    let gb: u64 = std::env::var("WYRMDROP_GB").map_or(2, |v| v.parse().unwrap());
    let at = server(60).await;
    let d = std::env::var("WYRMDROP_ORDNER").unwrap();
    let (from, to) = (
        tempfile::tempdir_in(&d).unwrap(),
        tempfile::tempdir_in(&d).unwrap(),
    );
    let f = from.path().join("viel.bin");
    let mut out = std::fs::File::create(&f).unwrap();
    for i in 0..gb * 64 {
        std::io::Write::write_all(&mut out, &content(16 << 20, i as u8)).unwrap();
    }
    drop(out);
    for relay in [false, true] {
        let to = to.path().join(relay.to_string());
        std::fs::create_dir(&to).unwrap();
        std::fs::write("/proc/self/clear_refs", "5").unwrap();
        let before = memory("VmRSS");
        let (_s, mut r) = paired(meet(at, "Bragi", relay), meet(at, "Mira", false), pick(&f)).await;
        let began = Instant::now();
        r.act.send(accept(&to)).await.unwrap();
        let done = r
            .view
            .wait_for(|v| matches!(v.phase, Phase::Done | Phase::Ended));
        let v = timeout(Duration::from_secs(300), done)
            .await
            .unwrap()
            .unwrap()
            .clone();
        assert_eq!(v.phase, Phase::Done, "{}", v.end);
        let s = began.elapsed().as_secs_f64();
        let speed = v.done as f64 / 1e6 / s;
        println!(
            "direkt {:?}: {s:.1} s, {speed:.0} MB/s, Speicher +{} MB",
            !relay,
            memory("VmHWM") - before
        );
        assert_eq!(sum(&f), sum(&to.join("viel.bin")));
        std::fs::remove_dir_all(&to).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_selected_content_counts_on_both_devices() {
    let at = server(60).await;
    let (from, to) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    for (name, data) in [("local", "original"), ("skip", "unused"), ("new", "abc")] {
        std::fs::write(from.path().join(name), data).unwrap();
    }
    std::fs::write(to.path().join("local"), "mine").unwrap();
    let mut files = pick(&from.path().join("local"));
    for name in ["skip", "new"] {
        files.add(&from.path().join(name), true).unwrap();
    }
    let (mut s, mut r) = paired(meet(at, "Bragi", true), meet(at, "Mira", true), files).await;
    r.act
        .send(Do::Accept {
            folder: to.path().into(),
            existing: Existing::Skip,
            skip: vec![1],
        })
        .await
        .unwrap();
    for x in [&mut r, &mut s] {
        let v = until(x, |v| v.phase == Phase::Done).await;
        assert_eq!(
            (v.saved, v.files, v.omitted(), v.done, v.total, v.reused),
            (1, 1, 2, 3, 3, 0)
        );
    }
    assert_eq!(std::fs::read(to.path().join("local")).unwrap(), b"mine");
    assert_eq!(std::fs::read(to.path().join("new")).unwrap(), b"abc");
    assert!(!to.path().join("skip").exists());
}
