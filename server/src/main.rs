use clap::Parser;
use duosound_server::audio_capture::{AudioCapture, SyntheticToneCapture};
use duosound_server::dsp::{DspControls, SpatialMode};
#[cfg(windows)]
use duosound_server::audio_capture::WasapiLoopbackCapture;
use duosound_server::control_server::{build_router, build_tls_config, AppState};
use duosound_server::net_info::{preferred_lan_adapter, DiscoveryBroadcaster};
use duosound_server::protocol::{DEFAULT_TCP_PORT, DEFAULT_UDP_PORT};
use duosound_server::security::{
    default_data_dir, generate_pairing_code, CertBundle, RateLimiter, TokenStore,
};
use duosound_server::udp_engine::{run_udp_engine, SessionManager, MAX_CLIENTS};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::net::UdpSocket;
use tracing::{error, info};

#[derive(Parser, Debug)]
#[command(name = "duosound-server", about = "DuoSound v3 Spatial 3D LAN audio server")]
struct Args {
    /// Run without system tray UI (used for automated tests and CLI servers)
    #[arg(long)]
    headless: bool,

    /// Emit deterministic 440 Hz L / 880 Hz R test tone instead of WASAPI loopback
    #[arg(long)]
    test_tone: bool,

    /// Bind TCP TLS control port
    #[arg(long, default_value_t = DEFAULT_TCP_PORT)]
    port: u16,

    /// Bind UDP encrypted audio port
    #[arg(long, default_value_t = DEFAULT_UDP_PORT)]
    udp_port: u16,

    /// Opus bitrate in bps (160k crisp studio stereo; auto-adapts gently on hotspot loss)
    #[arg(long, default_value_t = 160_000)]
    bitrate: u32,

    /// Opus frame size in ms (10 or 20; 20 ms halves Wi-Fi packet rate for cleaner hotspot audio)
    #[arg(long, default_value_t = 20)]
    frame_ms: u16,

    /// Override data directory (TLS cert + hashed device tokens)
    #[arg(long)]
    data_dir: Option<PathBuf>,

    /// Write initial pairing code to this file for automated E2E testing (never logged)
    #[arg(long)]
    write_code_file: Option<PathBuf>,

    /// Disable mDNS/UDP beacon advertising (useful in isolated CI tests)
    #[arg(long)]
    no_discovery: bool,

    /// Initial Spatial 3D preset: off, wide, 3d
    #[arg(long, default_value = "off")]
    spatial: String,

    /// Initial Audio Boost percentage (100..=200)
    #[arg(long, default_value_t = 100)]
    boost: u16,
}

fn hostname_string() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "DuoSound-PC".to_string())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    if args.frame_ms != 10 && args.frame_ms != 20 {
        anyhow::bail!("--frame-ms must be 10 or 20 (got {})", args.frame_ms);
    }
    if !(24_000..=256_000).contains(&args.bitrate) {
        anyhow::bail!("--bitrate must be between 24000 and 256000 (got {})", args.bitrate);
    }
    let data_dir = args.data_dir.unwrap_or_else(default_data_dir);
    let cert = CertBundle::load_or_create(&data_dir)?;
    let token_store = Arc::new(Mutex::new(TokenStore::load(&data_dir)?));
    let pairing_code = generate_pairing_code();

    if let Some(ref code_path) = args.write_code_file {
        std::fs::write(code_path, &pairing_code)?;
    }

    let server_name = hostname_string();
    let adapter = preferred_lan_adapter();
    let host_ip = adapter.as_ref().map(|a| a.ip).unwrap_or(std::net::Ipv4Addr::LOCALHOST);
    let prefix_len = adapter.as_ref().map(|a| a.prefix_len).unwrap_or(24);

    let sessions = Arc::new(SessionManager::new(MAX_CLIENTS));
    let pairing_code_arc = Arc::new(Mutex::new(pairing_code));
    let pairing_locked = Arc::new(AtomicBool::new(false));
    let streaming_enabled = Arc::new(AtomicBool::new(true));
    let dsp_controls = Arc::new(DspControls::new());
    dsp_controls.set_spatial_mode(match args.spatial.to_ascii_lowercase().as_str() {
        "wide" => SpatialMode::Wide,
        "3d" | "room" | "room3d" => SpatialMode::Room3d,
        _ => SpatialMode::Off,
    });
    dsp_controls.set_boost_pct(args.boost.clamp(100, 200));
    let stop = Arc::new(AtomicBool::new(false));

    let udp_addr: SocketAddr = ([0, 0, 0, 0], args.udp_port).into();
    let udp_socket = UdpSocket::bind(udp_addr).await?;
    // Configure WMM Voice QoS (DSCP EF = 0xB8) & larger send buffer to cut mobile hotspot loss
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        use windows::Win32::Networking::WinSock::{
            setsockopt, IPPROTO_IP, IP_TOS, SOCKET, SOL_SOCKET, SO_SNDBUF,
        };
        let raw = SOCKET(udp_socket.as_raw_socket() as usize);
        let sndbuf: i32 = 256 * 1024;
        let tos: i32 = 0xB8; // DSCP EF (Expedited Forwarding -> Wi-Fi WMM AC_VO priority)
        unsafe {
            let _ = setsockopt(
                raw,
                SOL_SOCKET,
                SO_SNDBUF,
                Some(std::slice::from_raw_parts(&sndbuf as *const i32 as *const u8, 4)),
            );
            let _ = setsockopt(
                raw,
                IPPROTO_IP.0,
                IP_TOS,
                Some(std::slice::from_raw_parts(&tos as *const i32 as *const u8, 4)),
            );
        }
    }
    let udp_socket = Arc::new(udp_socket);

    let capture: Box<dyn AudioCapture> = if args.test_tone {
        Box::new(SyntheticToneCapture::new(args.frame_ms))
    } else {
        #[cfg(windows)]
        {
            Box::new(WasapiLoopbackCapture::new(args.frame_ms))
        }
        #[cfg(not(windows))]
        {
            Box::new(SyntheticToneCapture::new(args.frame_ms))
        }
    };

    let _broadcaster = if args.no_discovery {
        None
    } else {
        Some(DiscoveryBroadcaster::start(
            server_name.clone(),
            host_ip,
            prefix_len,
            args.port,
            args.udp_port,
            cert.cert_fp.clone(),
        ))
    };

    let app_state = Arc::new(AppState {
        server_name: server_name.clone(),
        udp_port: args.udp_port,
        frame_ms: args.frame_ms,
        cert_fp: cert.cert_fp.clone(),
        pairing_code: Arc::clone(&pairing_code_arc),
        pairing_locked: Arc::clone(&pairing_locked),
        token_store: Arc::clone(&token_store),
        rate_limiter: Mutex::new(RateLimiter::new()),
        sessions: Arc::clone(&sessions),
    });

    let tls_cfg = build_tls_config(&cert).await?;
    let router = build_router(Arc::clone(&app_state));
    let tcp_addr: SocketAddr = ([0, 0, 0, 0], args.port).into();

    info!("DuoSound v3 listening on https://{host_ip}:{} (UDP :{})", args.port, args.udp_port);

    let udp_stop = Arc::clone(&stop);
    let udp_sessions = Arc::clone(&sessions);
    let udp_stream_flag = Arc::clone(&streaming_enabled);
    let udp_dsp = Arc::clone(&dsp_controls);
    let udp_sock_ui = Arc::clone(&udp_socket);
    let udp_task = tokio::spawn(async move {
        if let Err(e) = run_udp_engine(
            udp_socket,
            udp_sessions,
            capture,
            args.bitrate,
            args.frame_ms,
            udp_stream_flag,
            udp_dsp,
            udp_stop,
        )
        .await
        {
            error!("UDP engine error: {e}");
        }
    });

    let server_handle = axum_server::Handle::new();
    let shutdown_handle = server_handle.clone();
    let shutdown_stop = Arc::clone(&stop);
    tokio::spawn(async move {
        while !shutdown_stop.load(Ordering::Relaxed) {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
        shutdown_handle.shutdown();
    });

    let http_task = tokio::spawn(async move {
        if let Err(e) = axum_server::bind_rustls(tcp_addr, tls_cfg)
            .handle(server_handle)
            .serve(router.into_make_service_with_connect_info::<SocketAddr>())
            .await
        {
            error!("TLS control server error: {e}");
        }
    });

    #[cfg(windows)]
    if !args.headless {
        let tray_ctx = Arc::new(duosound_server::tray_ui::TrayContext::new(
            args.port,
            args.udp_port,
            cert.cert_fp,
            pairing_code_arc,
            pairing_locked,
            streaming_enabled,
            dsp_controls,
            Arc::clone(&stop),
            sessions,
            token_store,
            udp_sock_ui,
            data_dir,
        ));
        tokio::task::spawn_blocking(move || duosound_server::tray_ui::run_tray_loop(tray_ctx)).await??;
    } else {
        let _ = tokio::signal::ctrl_c().await;
        stop.store(true, Ordering::Relaxed);
    }

    #[cfg(not(windows))]
    {
        let _ = tokio::signal::ctrl_c().await;
        stop.store(true, Ordering::Relaxed);
    }

    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), http_task).await;
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), udp_task).await;
    Ok(())
}
