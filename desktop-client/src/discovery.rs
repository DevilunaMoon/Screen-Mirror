use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use log::{info, warn};
use mdns_sd::{ServiceDaemon, ServiceInfo};
use qrcode::{Color, QrCode};
use tokio::net::UdpSocket;

use crate::protocol::{
    DiscoveryBeacon, CONTROL_PORT, DISCOVERY_UDP_PORT, MDNS_SERVICE_TYPE, VIDEO_PORT,
};

#[derive(Debug, Clone)]
pub struct PairingInfo {
    pub host_name: String,
    pub lan_ip: String,
    pub pin: String,
    pub qr_uri: String,
}

pub fn detect_lan_ipv4() -> String {
    if let Ok(IpAddr::V4(v4)) = local_ip_address::local_ip() {
        if !v4.is_loopback() {
            return v4.to_string();
        }
    }
    if let Ok(ifaces) = local_ip_address::list_afinet_netifas() {
        for (_, ip) in ifaces {
            if let IpAddr::V4(v4) = ip {
                if !v4.is_loopback() && !v4.is_link_local() {
                    return v4.to_string();
                }
            }
        }
    }
    "127.0.0.1".to_string()
}

pub fn detect_hostname() -> String {
    hostname::get()
        .ok()
        .and_then(|os| os.into_string().ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Windows-PC".to_string())
}

pub fn generate_pin() -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    format!("{:04}", rng.gen_range(0..10000u16))
}

pub fn build_pairing_info() -> PairingInfo {
    let host_name = detect_hostname();
    let lan_ip = detect_lan_ipv4();
    let pin = generate_pin();
    let beacon = DiscoveryBeacon {
        name: host_name.clone(),
        video_port: VIDEO_PORT,
        control_port: CONTROL_PORT,
        pin: pin.clone(),
    };
    let qr_uri = beacon.qr_uri(&lan_ip);
    PairingInfo {
        host_name,
        lan_ip,
        pin,
        qr_uri,
    }
}

/// Prints a crisp terminal banner + Unicode QR code for instant pairing
pub fn print_console_pairing_banner(info: &PairingInfo) {
    println!("\n============================================================");
    println!("  SCREEN MIRROR — Wireless Android Receiver (v1.0.0)");
    println!("============================================================");
    println!("  Host Name    : {}", info.host_name);
    println!("  LAN IP       : {}", info.lan_ip);
    println!("  Pairing PIN  : {}", info.pin);
    println!("  Video Port   : TCP {}", VIDEO_PORT);
    println!("  Control Port : TCP {}", CONTROL_PORT);
    println!("  Discovery    : mDNS {} + UDP {}", MDNS_SERVICE_TYPE, DISCOVERY_UDP_PORT);
    println!("  QR URI       : {}", info.qr_uri);
    println!("============================================================\n");

    if let Ok(code) = QrCode::new(info.qr_uri.as_bytes()) {
        let width = code.width();
        let quiet = 1usize;
        let total = width + quiet * 2;
        let is_dark = |x: usize, y: usize| -> bool {
            if x < quiet || y < quiet || x >= width + quiet || y >= width + quiet {
                false
            } else {
                code[(x - quiet, y - quiet)] == Color::Dark
            }
        };
        for y in (0..total).step_by(2) {
            let mut line = String::with_capacity(total + 4);
            line.push_str("  ");
            for x in 0..total {
                let top = is_dark(x, y);
                let bottom = if y + 1 < total { is_dark(x, y + 1) } else { false };
                let ch = match (top, bottom) {
                    (true, true) => '█',
                    (true, false) => '▀',
                    (false, true) => '▄',
                    (false, false) => ' ',
                };
                line.push(ch);
            }
            println!("{}", line);
        }
        println!();
    }
}

/// Registers `_screenmirror._tcp.local.` via mDNS. Keep the returned ServiceDaemon alive.
pub fn start_mdns_advertiser(info: &PairingInfo) -> Option<ServiceDaemon> {
    let mdns = match ServiceDaemon::new() {
        Ok(d) => d,
        Err(e) => {
            warn!("mDNS daemon unavailable (UDP discovery still active): {}", e);
            return None;
        }
    };

    let instance_name = format!("ScreenMirror-{}", info.host_name.replace('.', "-"));
    let host_fqdn = format!("{}.local.", info.host_name.replace(' ', "-"));

    let mut properties = HashMap::new();
    properties.insert("name".to_string(), info.host_name.clone());
    properties.insert("video_port".to_string(), VIDEO_PORT.to_string());
    properties.insert("control_port".to_string(), CONTROL_PORT.to_string());
    properties.insert("pin".to_string(), info.pin.clone());

    match ServiceInfo::new(
        MDNS_SERVICE_TYPE,
        &instance_name,
        &host_fqdn,
        info.lan_ip.as_str(),
        VIDEO_PORT,
        properties,
    ) {
        Ok(service_info) => {
            if let Err(e) = mdns.register(service_info) {
                warn!("mDNS register failed (UDP discovery still active): {}", e);
                return None;
            }
            info!(
                "Advertising mDNS service {} as {} ({}:{})",
                MDNS_SERVICE_TYPE, instance_name, info.lan_ip, VIDEO_PORT
            );
            Some(mdns)
        }
        Err(e) => {
            warn!("Failed to build mDNS ServiceInfo: {}", e);
            None
        }
    }
}

/// Broadcasts the JSON discovery beacon every 1s on UDP port 9876
pub async fn run_udp_discovery_beacon(info: PairingInfo) {
    let beacon = DiscoveryBeacon {
        name: info.host_name.clone(),
        video_port: VIDEO_PORT,
        control_port: CONTROL_PORT,
        pin: info.pin.clone(),
    };
    let payload = match serde_json::to_vec(&beacon) {
        Ok(p) => p,
        Err(e) => {
            warn!("Failed to serialize discovery beacon: {}", e);
            return;
        }
    };

    let socket = match UdpSocket::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))).await {
        Ok(s) => s,
        Err(e) => {
            warn!("Failed to bind UDP discovery socket: {}", e);
            return;
        }
    };

    if let Err(e) = socket.set_broadcast(true) {
        warn!("Failed to enable UDP broadcast: {}", e);
    }

    let global_bcast = SocketAddr::from((Ipv4Addr::BROADCAST, DISCOVERY_UDP_PORT));
    let subnet_bcast = info
        .lan_ip
        .parse::<Ipv4Addr>()
        .ok()
        .map(|ip| {
            let o = ip.octets();
            SocketAddr::from((Ipv4Addr::new(o[0], o[1], o[2], 255), DISCOVERY_UDP_PORT))
        });

    info!(
        "UDP discovery beacon active on port {} (broadcast)",
        DISCOVERY_UDP_PORT
    );

    let mut interval = tokio::time::interval(Duration::from_secs(1));
    loop {
        interval.tick().await;
        let _ = socket.send_to(&payload, global_bcast).await;
        if let Some(sub) = subnet_bcast {
            if sub != global_bcast {
                let _ = socket.send_to(&payload, sub).await;
            }
        }
    }
}

