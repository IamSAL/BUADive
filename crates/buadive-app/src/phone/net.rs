//! Where phones reach this Mac: its Tailscale address, or the one network the user agreed to.
use super::pair::{hex, write_private};
use super::setup::Problem;
use anyhow::{Context, Result, ensure};
use buadive_core::{AppConfig, DEVICE, PhoneMode};
use chrono::Datelike;
use futures_util::future::BoxFuture;
use parking_lot::Mutex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
#[cfg(any(windows, test))]
use std::ffi::OsString;
#[cfg(not(windows))]
use std::net::UdpSocket;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::task::JoinSet;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};

const PUBLIC_PORT: u16 = 8443;
/// A command that changes Tailscale's settings isn't repeated sooner than this.
const PUBLISH_AGAIN: Duration = Duration::from_secs(60);
/// How long other computers have to say that they run Dive.
const HELLO_TIME: Duration = Duration::from_secs(3);
pub(super) const MAX_HELLO: usize = 4 * 1024;

/// The part of this Mac the server depends on. Tests bring their own.
pub(super) struct Machine {
    pub dir: PathBuf,
    pub tailscale: Vec<PathBuf>,
    pub tailscale_port: u16,
    pub wifi_port: u16,
    /// Where a phone signs in to get Control. `None` where its user allows that with a switch instead:
    /// nothing is connected to there, because it would be someone else's program.
    pub screen_sharing: Option<SocketAddr>,
    pub network: Arc<dyn Fn() -> Option<Network> + Send + Sync>,
    /// What `/api/hello` says at a base address.
    pub hello: Arc<dyn Fn(String, Vec<IpAddr>) -> BoxFuture<'static, Option<Value>> + Send + Sync>,
    pub published: Mutex<Option<(Instant, Problem)>>,
}

impl Machine {
    pub fn this() -> Self {
        Self {
            dir: AppConfig::config_path().parent().expect("the settings file has a folder").to_owned(),
            #[cfg(windows)]
            tailscale: tailscale_places(std::env::var_os("ProgramFiles"), std::env::var_os("PATH")),
            #[cfg(not(windows))]
            tailscale: ["/usr/local/bin/tailscale", "/opt/homebrew/bin/tailscale", "/Applications/Tailscale.app/Contents/MacOS/Tailscale"]
                .map(PathBuf::from).to_vec(),
            tailscale_port: 8788,
            wifi_port: 8789,
            screen_sharing: cfg!(target_os = "macos").then(|| SocketAddr::from(([127, 0, 0, 1], 5900))),
            network: Arc::new(network),
            hello: Arc::new(|base, at| Box::pin(hello(base, at))),
            published: Mutex::new(None),
        }
    }
}

/// What the settings ask for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Wanted {
    Nothing,
    Tailscale,
    Wifi(Option<String>),
}

impl Wanted {
    pub fn by(config: &AppConfig) -> Self {
        match (config.phone_page, config.phone_mode) {
            (false, _) => Self::Nothing,
            (true, PhoneMode::Tailscale) => Self::Tailscale,
            (true, PhoneMode::Wifi) => Self::Wifi(config.phone_wifi_network.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Network {
    pub id: String,
    pub address: Ipv4Addr,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Route {
    pub bind: SocketAddr,
    /// The only `Host` this listener answers to.
    pub host: String,
    pub via: Via,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Via {
    /// With the login this Mac uses.
    Tailscale(String),
    /// With the network the user agreed to.
    Wifi(String),
}

impl Route {
    pub fn base(&self) -> String {
        format!("https://{}", self.host)
    }

    /// The part all computers of this tailnet share, with the port. `None` on Wi-Fi.
    pub fn tailnet(&self) -> Option<&str> {
        matches!(self.via, Via::Tailscale(_)).then(|| self.host.split_once('.'))?.map(|(_, net)| net)
    }

    /// Whether `origin` is Dive's page on another computer of this tailnet.
    pub fn sibling(&self, origin: &str) -> bool {
        let Some((name, net)) = origin.strip_prefix("https://").and_then(|host| host.split_once('.')) else { return false };
        Some(net) == self.tailnet() && origin != self.base()
            && !name.is_empty() && name.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
    }
}

pub(super) async fn route(machine: &Machine, wanted: &Wanted) -> Result<Option<Route>, Problem> {
    match wanted {
        Wanted::Nothing => Ok(None),
        Wanted::Tailscale => tailscale(machine).await.map(Some),
        Wanted::Wifi(None) => Err(Problem::WifiNotAgreed),
        Wanted::Wifi(Some(agreed)) => {
            let look = Arc::clone(&machine.network);
            let network = tokio::task::spawn_blocking(move || look()).await.ok().flatten().ok_or(Problem::NoNetwork)?;
            if network.id != *agreed { return Err(Problem::OtherNetwork); }
            #[cfg(windows)]
            if let Some(reason) = super::firewall::problem(network.address, machine.wifi_port).await {
                return Err(Problem::Failed(reason));
            }
            // Not 0.0.0.0: Dive must not answer on other networks this Mac is on at the same time.
            let bind = SocketAddr::from((network.address, machine.wifi_port));
            Ok(Some(Route { bind, host: bind.to_string(), via: Via::Wifi(network.id) }))
        }
    }
}

async fn tailscale(machine: &Machine) -> Result<Route, Problem> {
    let program = machine.tailscale.iter().find(|p| p.is_file()).ok_or(Problem::NoTailscale)?;
    let status = read(program, &["status", "--json"]).await.map_err(|_| Problem::TailscaleOff)?;
    let name = status["Self"]["DNSName"].as_str().unwrap_or_default().trim_end_matches('.').to_ascii_lowercase();
    let login = status["User"][status["Self"]["UserID"].to_string()]["LoginName"].as_str().unwrap_or_default();
    if status["BackendState"] != "Running" || name.is_empty() || login.is_empty() {
        return Err(Problem::TailscaleOff);
    }
    if !login.contains('@') {
        return Err(Problem::Failed(format!("This {DEVICE} is in Tailscale without a personal login. Sign in to Tailscale with your own account.")));
    }
    if status["CertDomains"].as_array().is_none_or(Vec::is_empty) {
        return Err(Problem::Failed("Tailscale can't encrypt web pages yet. In its admin console, open DNS and turn on MagicDNS and HTTPS certificates.".into()));
    }
    let host = format!("{name}:{PUBLIC_PORT}");
    publish(machine, program, &host).await?;
    let bind = SocketAddr::from(([127, 0, 0, 1], machine.tailscale_port));
    Ok(Route { bind, host, via: Via::Tailscale(login.to_owned()) })
}

struct Peer {
    base: String,
    name: String,
    at: Vec<IpAddr>,
    online: bool,
}

/// The user's other computers in this tailnet: address, name and whether each is online. Those of other
/// people, also ones they share, are left out.
async fn peers(machine: &Machine, route: &Route) -> Result<Vec<Peer>> {
    let program = machine.tailscale.iter().find(|p| p.is_file()).context("Tailscale is gone")?;
    let status: Value = serde_json::from_slice(&run(program, &["status", "--json"], HELLO_TIME).await?)?;
    let me = &status["Self"]["UserID"];
    ensure!(!me.is_null(), "Tailscale is off");
    Ok(status["Peer"].as_object().into_iter().flat_map(|peers| peers.values())
        .filter(|peer| peer["UserID"] == *me && peer["ShareeNode"] != true)
        .filter_map(|peer| {
            let host = peer["DNSName"].as_str()?.trim_end_matches('.').to_ascii_lowercase();
            let name = peer["HostName"].as_str().filter(|name| !name.is_empty()).unwrap_or(host.split('.').next()?);
            let at = peer["TailscaleIPs"].as_array().into_iter().flatten().filter_map(|ip| ip.as_str()?.parse().ok()).collect();
            Some(Peer { base: format!("https://{host}:{PUBLIC_PORT}"), name: name.to_owned(), at, online: peer["Online"] == true })
        })
        .filter(|peer| route.sibling(&peer.base)).collect())
}

/// Whether `page` comes from another computer of the same user.
pub(super) async fn own(machine: &Machine, route: &Route, page: &str) -> Result<bool> {
    Ok(peers(machine, route).await?.iter().any(|peer| peer.base == page))
}

/// The user's other computers that run Dive, by name. `old` are those whose Dive can't be added yet.
pub(super) async fn computers(machine: &Machine, route: &Route) -> Vec<Value> {
    if route.tailnet().is_none() { return Vec::new(); }
    let peers = peers(machine, route).await.unwrap_or_else(|e| {
        tracing::warn!("Tailscale didn't say which computers there are: {e:#}");
        Vec::new()
    });
    let mut asked = JoinSet::new();
    for Peer { base, name: host, at, .. } in peers.into_iter().filter(|peer| peer.online) {
        let hello = (machine.hello)(base.clone(), at);
        asked.spawn(async move {
            let about = tokio::time::timeout(HELLO_TIME, hello).await.ok()??;
            if about["old"] == true { return Some(json!({ "base": base, "name": host, "os": null, "old": true })); }
            let (name, os) = (about["name"].as_str()?.trim(), about["os"].as_str()?);
            if about["dive"] != true || name.is_empty() || !["mac", "windows", "linux"].contains(&os) { return None; }
            Some(json!({ "base": base, "name": name.chars().take(60).collect::<String>(), "os": os }))
        });
    }
    let mut found: Vec<_> = asked.join_all().await.into_iter().flatten().collect();
    found.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    found
}

/// A Dive from before there could be several refuses this as it does everything else, which says it is one.
///
/// `at` is where Tailscale says it is: a computer can have Tailscale's names switched off, and then finds none of them.
pub(super) async fn hello(base: String, at: Vec<IpAddr>) -> Option<Value> {
    let mut client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).no_proxy();
    if !at.is_empty() {
        let host = reqwest::Url::parse(&base).ok()?.host_str()?.to_owned();
        // Port 0 stands for the one in the address.
        client = client.resolve_to_addrs(&host, &at.into_iter().map(|ip| SocketAddr::new(ip, 0)).collect::<Vec<_>>());
    }
    let mut answer = client.build().ok()?.get(format!("{base}/api/hello")).send().await.ok()?;
    let status = answer.status().as_u16();
    if ![200, 401].contains(&status) { return None; }
    let mut body = Vec::new();
    while let Some(part) = answer.chunk().await.ok()? {
        body.extend_from_slice(&part);
        if body.len() > MAX_HELLO { return None; }
    }
    let about: Value = serde_json::from_slice(&body).ok()?;
    if status == 200 { Some(about) } else { (about["reason"] == "unpaired").then(|| json!({ "old": true })) }
}

/// Adds Dive's own entry to `tailscale serve` when it is missing.
async fn publish(machine: &Machine, program: &Path, host: &str) -> Result<(), Problem> {
    let target = format!("http://127.0.0.1:{}", machine.tailscale_port);
    let serve = read(program, &["serve", "status", "--json"]).await
        .map_err(|_| Problem::Failed("Tailscale didn't say what it shares. Update Tailscale, then try again.".into()))?;
    if serve["Web"][host]["Handlers"]["/"]["Proxy"] == target {
        *machine.published.lock() = None;
        return Ok(());
    }
    let suffix = format!(":{PUBLIC_PORT}");
    // After this Mac was renamed, Dive's entry is still there under the old name.
    let ours = serve["Web"].as_object().is_some_and(|web| {
        let mut entries = web.iter().filter(|(name, _)| name.ends_with(&suffix)).peekable();
        entries.peek().is_some() && entries.all(|(_, entry)| entry["Handlers"]["/"]["Proxy"] == target)
    });
    if !serve["TCP"][PUBLIC_PORT.to_string()].is_null() && !ours {
        return Err(Problem::Failed(format!("Another app already uses port {PUBLIC_PORT} in Tailscale. Remove it there, then try again.")));
    }
    if let Some((at, problem)) = &*machine.published.lock() && at.elapsed() < PUBLISH_AGAIN {
        return Err(problem.clone());
    }
    // Whoever holds the port would get every phone's requests, cookie included.
    if taken(machine.tailscale_port) {
        return Err(Problem::Failed(format!("Another app uses port {} on this {DEVICE}. Quit it, then try again.", machine.tailscale_port)));
    }
    let port = format!("--https={PUBLIC_PORT}");
    let result = run(program, &["serve", "--bg", &port, &target], Duration::from_secs(15)).await.map_err(|e| {
        tracing::warn!("tailscale serve failed: {e:#}");
        Problem::Failed(format!("Tailscale didn't share Dive. To see why, run this in {}: tailscale serve --bg {port} {target}",
            if cfg!(windows) { "PowerShell" } else { "Terminal" }))
    });
    *machine.published.lock() = result.as_ref().err().map(|problem| (Instant::now(), problem.clone()));
    result.map(drop)
}

/// Takes Dive's own entry away again, so phones never reach something else on its port.
pub(super) async fn withdraw(machine: &Machine) {
    let Some(program) = machine.tailscale.iter().find(|p| p.is_file()) else { return };
    let target = format!("http://127.0.0.1:{}", machine.tailscale_port);
    let suffix = format!(":{PUBLIC_PORT}");
    let Ok(serve) = read(program, &["serve", "status", "--json"]).await else { return };
    let ours = serve["Web"].as_object().is_some_and(|web| {
        let mut entries = web.iter().filter(|(name, _)| name.ends_with(&suffix)).peekable();
        entries.peek().is_some() && entries.all(|(_, entry)| {
            entry["Handlers"].as_object().is_some_and(|h| h.len() == 1) && entry["Handlers"]["/"]["Proxy"] == target
        })
    });
    if ours && let Err(e) = run(program, &["serve", &format!("--https={PUBLIC_PORT}"), "off"], Duration::from_secs(15)).await {
        tracing::warn!("Tailscale still shares Dive's port: {e:#}");
    }
}

/// Whether another program holds `port`.
#[cfg(not(windows))]
fn taken(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_err()
}

/// Windows lets 127.0.0.1 be bound next to a program that holds every address, but not every address next
/// to a program that holds any. It never listens, because that would make Windows Firewall ask.
#[cfg(windows)]
fn taken(port: u16) -> bool {
    super::pc::hold(SocketAddr::from(([0, 0, 0, 0], port))).is_err()
}

pub(super) async fn listen(address: SocketAddr) -> std::io::Result<TcpListener> {
    #[cfg(windows)]
    return super::pc::hold(address)?.listen(1024);
    #[cfg(not(windows))]
    TcpListener::bind(address).await
}

async fn read(program: &Path, args: &[&str]) -> Result<Value> {
    let limit = Duration::from_secs(8);
    // Without an answer every phone is disconnected, so a busy Mac gets a second try.
    let answer = match run(program, args, limit).await {
        Err(_) => run(program, args, limit).await?,
        Ok(answer) => answer,
    };
    Ok(serde_json::from_slice(&answer)?)
}

async fn run(program: &Path, args: &[&str], limit: Duration) -> Result<Vec<u8>> {
    // The program inside Tailscale.app opens its window instead when it doesn't think a terminal started it.
    let mut command = tokio::process::Command::new(program);
    command.args(args).env("TAILSCALE_BE_CLI", "true").stdin(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let output = tokio::time::timeout(limit, command.output()).await.context("no answer")??;
    ensure!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr).trim());
    Ok(output.stdout)
}

/// Where the installer puts it, then wherever else the user can run it from.
#[cfg(any(windows, test))]
fn tailscale_places(program_files: Option<OsString>, path: Option<OsString>) -> Vec<PathBuf> {
    program_files.map(|dir| PathBuf::from(dir).join("Tailscale")).into_iter()
        .chain(path.iter().flat_map(std::env::split_paths))
        .filter(|dir| dir.is_absolute()).map(|dir| dir.join("tailscale.exe")).collect()
}

#[cfg(windows)]
pub(crate) fn tailscale_program() -> Option<PathBuf> {
    Machine::this().tailscale.into_iter().find(|p| p.is_file())
}

#[cfg(windows)]
pub(super) use super::pc::network;

/// macOS keeps the Wi-Fi's name from apps, so its router stands for it.
#[cfg(not(windows))]
pub(super) fn network() -> Option<Network> {
    let (gateway, interface) = default_gateway(&output("/usr/sbin/netstat", &["-rn", "-f", "inet"])?)?;
    let router = UdpSocket::bind("0.0.0.0:0").ok()?;
    router.connect((gateway, 9)).ok()?;
    let IpAddr::V4(address) = router.local_addr().ok()?.ip() else { return None };
    for attempt in 0..4 {
        if let Some(hardware) = hardware_address(&output("/usr/sbin/arp", &["-n", &gateway.to_string()])?, &interface) {
            return Some(Network { id: format!("{gateway} {hardware}"), address });
        }
        // macOS only learns the router's hardware address by sending it something.
        if attempt < 3 {
            let _ = router.send(&[0]);
            std::thread::sleep(Duration::from_millis(150));
        }
    }
    None
}

/// The first one on a real network, so a VPN doesn't count.
#[cfg(any(not(windows), test))]
fn default_gateway(routes: &str) -> Option<(Ipv4Addr, String)> {
    routes.lines().find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [ "default", gateway, _, interface, .. ] = fields[..] else { return None };
        interface.starts_with("en").then_some(())?;
        Some((gateway.parse().ok()?, interface.to_owned()))
    })
}

#[cfg(any(not(windows), test))]
fn hardware_address(entries: &str, interface: &str) -> Option<String> {
    entries.lines().find_map(|line| {
        let (_, rest) = line.split_once(" at ")?;
        let (hardware, rest) = rest.split_once(" on ")?;
        (hardware.contains(':') && rest.split(' ').next() == Some(interface)).then(|| hardware.to_owned())
    })
}

/// A default route of Windows.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Way {
    pub gateway: Ipv4Addr,
    /// Windows' lasting number for the network adapter.
    pub adapter: u64,
    /// The adapter's IANA type.
    pub kind: u32,
    /// Windows knows a device with a socket or an antenna behind it.
    pub real: bool,
    pub up: bool,
    /// Windows takes the lowest.
    pub metric: u32,
}

/// The one Windows prefers on real Ethernet or Wi-Fi. VPNs have another type, or no device.
#[cfg(any(windows, test))]
pub(super) fn real_way(ways: &[Way]) -> Option<Way> {
    const ETHERNET: u32 = 6;
    const WIFI: u32 = 71;
    ways.iter().filter(|w| w.up && w.real && matches!(w.kind, ETHERNET | WIFI) && !w.gateway.is_unspecified())
        .min_by_key(|w| w.metric).copied()
}

/// `None` while the router hasn't said it.
#[cfg(any(windows, test))]
pub(super) fn hardware_name(address: &[u8]) -> Option<String> {
    address.iter().any(|b| *b != 0).then(|| address.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":"))
}

#[cfg(not(windows))]
fn output(program: &str, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new(program).args(args).output().ok()?;
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub(super) fn computer_name() -> String {
    let name = std::env::var("COMPUTERNAME").ok();
    #[cfg(not(windows))]
    let name = name.or_else(|| output("/usr/sbin/scutil", &["--get", "ComputerName"]));
    name.map(|name| name.trim().to_owned()).filter(|name| !name.is_empty())
        .unwrap_or_else(|| format!("Your {DEVICE}"))
}

/// Dive's own certificate for `address`, and the SHA-256 the Android app checks. Each address keeps its
/// certificate, so a phone that trusts it isn't asked again when this Mac gets the address back.
pub(super) fn certificate(dir: &Path, address: IpAddr) -> Result<(TlsAcceptor, String)> {
    let file = dir.join("phone-certificates").join(format!("{address}.pem"));
    let load = || -> Result<_> {
        let pem = std::fs::read(&file)?;
        Ok((CertificateDer::from_pem_slice(&pem)?, PrivateKeyDer::from_pem_slice(&pem)?))
    };
    let (certificate, key) = match load() {
        Ok(pair) => pair,
        Err(_) => {
            let key = rcgen::KeyPair::generate()?;
            let mut params = rcgen::CertificateParams::new(vec![address.to_string()])?;
            params.distinguished_name = rcgen::DistinguishedName::new();
            params.distinguished_name.push(rcgen::DnType::CommonName, "BUA Dive");
            params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
            let year = chrono::Utc::now().year();
            params.not_before = rcgen::date_time_ymd(year - 1, 1, 1);
            params.not_after = rcgen::date_time_ymd(year + 20, 1, 1);
            let pem = params.self_signed(&key)?.pem() + &key.serialize_pem();
            write_private(&file, pem.as_bytes())?;
            load()?
        }
    };
    let pin = hex(&Sha256::digest(&certificate));
    #[expect(deprecated, reason = "the other provider needs a C toolchain to build")]
    let provider = tokio_rustls::rustls::crypto::ring::default_provider();
    let mut config = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![certificate], key)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok((TlsAcceptor::from(Arc::new(config)), pin))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_router_is_found_and_a_vpn_is_not_mistaken_for_it() {
        let routes = "Routing tables\n\nInternet:\nDestination        Gateway            Flags               Netif Expire\n\
            default            10.9.0.1           UGScg               utun3\n\
            default            link#26            UCSIg           bridge100      !\n\
            default            192.168.0.1        UGScg                 en0\n127                127.0.0.1          UCS                   lo0\n";
        assert_eq!(default_gateway(routes), Some((Ipv4Addr::new(192, 168, 0, 1), "en0".into())));
        assert_eq!(default_gateway("default link#31 UCSIg utun5\n"), None);
        let entry = "? (192.168.0.1) at e4:0:c4:7f:3:52 on en0 ifscope [ethernet]\n";
        assert_eq!(hardware_address(entry, "en0").as_deref(), Some("e4:0:c4:7f:3:52"));
        assert_eq!(hardware_address(entry, "en1"), None);
        assert_eq!(hardware_address("? (192.168.0.1) at (incomplete) on en0 ifscope [ethernet]\n", "en0"), None);
        assert_eq!(hardware_address("192.168.0.1 (192.168.0.1) -- no entry\n", "en0"), None);
    }

    #[test]
    fn a_pc_is_on_the_network_of_its_real_adapter() {
        let home = Way { gateway: Ipv4Addr::new(192, 168, 0, 1), adapter: 1, kind: 71, real: true, up: true, metric: 45 };
        let cable = Way { adapter: 2, kind: 6, metric: 25, ..home };
        let wireguard = Way { adapter: 3, kind: 53, real: false, metric: 0, ..home };
        let openvpn = Way { kind: 6, ..wireguard };
        assert_eq!(real_way(&[wireguard, home, openvpn]), Some(home));
        assert_eq!(real_way(&[home, cable]), Some(cable));
        assert_eq!(real_way(&[home, Way { up: false, ..cable }]), Some(home));
        assert_eq!(real_way(&[Way { gateway: Ipv4Addr::UNSPECIFIED, ..cable }]), None);
        assert_eq!(real_way(&[wireguard, openvpn]), None);

        assert_eq!(hardware_name(&[0xe4, 0, 0xc4, 0x7f, 3, 0x52]).as_deref(), Some("e4:00:c4:7f:03:52"));
        assert_eq!(hardware_name(&[0; 6]), None);
        assert_eq!(hardware_name(&[]), None);
    }

    #[test]
    fn tailscale_is_looked_for_where_it_installs_and_then_in_the_path() {
        let root = std::env::temp_dir();
        let path = std::env::join_paths([PathBuf::from("here"), root.join("tools")]).unwrap();
        assert_eq!(tailscale_places(Some(root.join("Program Files").into()), Some(path)),
            [root.join("Program Files").join("Tailscale").join("tailscale.exe"), root.join("tools").join("tailscale.exe")],
            "a program next to whatever is open is never run");
        assert!(tailscale_places(None, None).is_empty());
    }

    #[tokio::test]
    async fn a_port_another_program_holds_is_noticed() {
        let address = SocketAddr::from(([127, 0, 0, 1], 0));
        let held = listen(address).await.unwrap();
        let port = held.local_addr().unwrap().port();
        assert!(taken(port));
        assert!(listen(held.local_addr().unwrap()).await.is_err());
        #[cfg(windows)]
        {
            let everywhere = super::super::pc::hold(SocketAddr::from(([0, 0, 0, 0], 0))).unwrap();
            assert!(taken(everywhere.local_addr().unwrap().port()));
        }
    }
}
