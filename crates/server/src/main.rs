use anyhow::{Context, Result, ensure};
use std::net::{Ipv6Addr, SocketAddr};
use wyrmdrop_server::{Settings, mirror, router};

#[tokio::main]
async fn main() -> Result<()> {
    if std::env::args().nth(1).as_deref() == Some("gesund") {
        tokio::net::TcpStream::connect("127.0.0.1:8080").await?;
        return Ok(());
    }
    let access = std::env::var("WYRMDROP_KENNWORT").unwrap_or_default();
    ensure!(
        access.chars().count() >= 12,
        "WYRMDROP_KENNWORT braucht mindestens 12 Zeichen"
    );
    let on = |n: &str| std::env::var(n).is_ok_and(|v| v == "1");
    let udp = std::env::var("WYRMDROP_UDP_PORT").unwrap_or("8444".into());
    let udp: u16 = udp
        .parse()
        .context("WYRMDROP_UDP_PORT ist keine Portnummer")?;
    if udp != 0 {
        let socket = tokio::net::UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 8444)).await?;
        tokio::spawn(mirror(socket));
    }
    let set = Settings {
        access,
        proxy: on("WYRMDROP_PROXY"),
        mirror: (udp != 0).then_some(udp),
        ..Settings::default()
    };
    let listen = tokio::net::TcpListener::bind((Ipv6Addr::UNSPECIFIED, 8080)).await?;
    println!("WyrmDrop hört auf Port 8080");
    let app = router(set).into_make_service_with_connect_info::<SocketAddr>();
    axum::serve(listen, app)
        .with_graceful_shutdown(async {
            #[cfg(unix)]
            {
                use tokio::signal::unix::{SignalKind, signal};
                if let Ok(mut s) = signal(SignalKind::terminate()) {
                    tokio::select! { _ = s.recv() => (), _ = tokio::signal::ctrl_c() => () }
                    std::process::exit(0)
                }
            }
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
