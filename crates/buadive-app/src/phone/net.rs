//! Where phones reach this Mac: its Tailscale address, or the one network the user agreed to.
use super::pair::{hex, write_private};
use super::setup::Problem;
use anyhow::{Context, Result, ensure};
use buadive_core::{AppConfig, PhoneMode};
use chrono::Datelike;
use futures_util::future::BoxFuture;
use parking_lot::Mutex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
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
    pub screen_sharing: SocketAddr,
    pub network: Arc<dyn Fn() -> Option<Network> + Send + Sync>,
    /// What `/api/hello` says at a base address.
    pub hello: Arc<dyn Fn(String) -> BoxFuture<'static, Option<Value>> + Send + Sync>,
    pub published: Mutex<Option<(Instant, Problem)>>,
}

impl Machine {
    pub fn this() -> Self {
        Self {
            dir: AppConfig::config_path().parent().expect("the settings file has a folder").to_owned(),
            tailscale: ["/usr/local/bin/tailscale", "/opt/homebrew/bin/tailscale", "/Applications/Tailscale.app/Contents/MacOS/Tailscale"]
                .map(PathBuf::from).to_vec(),
            tailscale_port: 8788,
            wifi_port: 8789,
            screen_sharing: SocketAddr::from(([127, 0, 0, 1], 5900)),
            network: Arc::new(network),
            hello: Arc::new(|base| Box::pin(hello(base))),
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
        return Err(Problem::Failed("This Mac is in Tailscale without a personal login. Sign in to Tailscale with your own account.".into()));
    }
    if status["CertDomains"].as_array().is_none_or(Vec::is_empty) {
        return Err(Problem::Failed("Tailscale can't encrypt web pages yet. In its admin console, open DNS and turn on MagicDNS and HTTPS certificates.".into()));
    }
    let host = format!("{name}:{PUBLIC_PORT}");
    publish(machine, program, &host).await?;
    let bind = SocketAddr::from(([127, 0, 0, 1], machine.tailscale_port));
    Ok(Route { bind, host, via: Via::Tailscale(login.to_owned()) })
}

/// The user's other computers in this tailnet: address, name and whether each is online. Those of other
/// people, also ones they share, are left out.
async fn peers(machine: &Machine, route: &Route) -> Result<Vec<(String, String, bool)>> {
    let program = machine.tailscale.iter().find(|p| p.is_file()).context("Tailscale is gone")?;
    let status: Value = serde_json::from_slice(&run(program, &["status", "--json"], HELLO_TIME).await?)?;
    let me = &status["Self"]["UserID"];
    ensure!(!me.is_null(), "Tailscale is off");
    Ok(status["Peer"].as_object().into_iter().flat_map(|peers| peers.values())
        .filter(|peer| peer["UserID"] == *me && peer["ShareeNode"] != true)
        .filter_map(|peer| {
            let host = peer["DNSName"].as_str()?.trim_end_matches('.').to_ascii_lowercase();
            let name = peer["HostName"].as_str().filter(|name| !name.is_empty()).unwrap_or(host.split('.').next()?);
            Some((format!("https://{host}:{PUBLIC_PORT}"), name.to_owned(), peer["Online"] == true))
        })
        .filter(|(base, ..)| route.sibling(base)).collect())
}

/// Whether `page` comes from another computer of the same user.
pub(super) async fn own(machine: &Machine, route: &Route, page: &str) -> Result<bool> {
    Ok(peers(machine, route).await?.iter().any(|(base, ..)| base == page))
}

/// The user's other computers that run Dive, by name. `old` are those whose Dive can't be added yet.
pub(super) async fn computers(machine: &Machine, route: &Route) -> Vec<Value> {
    if route.tailnet().is_none() { return Vec::new(); }
    let peers = peers(machine, route).await.unwrap_or_else(|e| {
        tracing::warn!("Tailscale didn't say which computers there are: {e:#}");
        Vec::new()
    });
    let mut asked = JoinSet::new();
    for (base, host, _) in peers.into_iter().filter(|(.., online)| *online) {
        let hello = (machine.hello)(base.clone());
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
pub(super) async fn hello(base: String) -> Option<Value> {
    static CLIENT: LazyLock<Option<reqwest::Client>> = LazyLock::new(|| {
        reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).no_proxy().build().ok()
    });
    let mut answer = CLIENT.as_ref()?.get(format!("{base}/api/hello")).send().await.ok()?;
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
    if std::net::TcpListener::bind(("127.0.0.1", machine.tailscale_port)).is_err() {
        return Err(Problem::Failed(format!("Another app uses port {} on this Mac. Quit it, then try again.", machine.tailscale_port)));
    }
    let port = format!("--https={PUBLIC_PORT}");
    let result = run(program, &["serve", "--bg", &port, &target], Duration::from_secs(15)).await.map_err(|e| {
        tracing::warn!("tailscale serve failed: {e:#}");
        Problem::Failed(format!("Tailscale didn't share Dive. To see why, run this in Terminal: tailscale serve --bg {port} {target}"))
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
    let output = tokio::process::Command::new(program).args(args).env("TAILSCALE_BE_CLI", "true").stdin(Stdio::null()).kill_on_drop(true).output();
    let output = tokio::time::timeout(limit, output).await.context("no answer")??;
    ensure!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr).trim());
    Ok(output.stdout)
}

/// macOS keeps the Wi-Fi's name from apps, so its router stands for it.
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
fn default_gateway(routes: &str) -> Option<(Ipv4Addr, String)> {
    routes.lines().find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [ "default", gateway, _, interface, .. ] = fields[..] else { return None };
        interface.starts_with("en").then_some(())?;
        Some((gateway.parse().ok()?, interface.to_owned()))
    })
}

fn hardware_address(entries: &str, interface: &str) -> Option<String> {
    entries.lines().find_map(|line| {
        let (_, rest) = line.split_once(" at ")?;
        let (hardware, rest) = rest.split_once(" on ")?;
        (hardware.contains(':') && rest.split(' ').next() == Some(interface)).then(|| hardware.to_owned())
    })
}

fn output(program: &str, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new(program).args(args).output().ok()?;
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub(super) fn computer_name() -> String {
    std::env::var("COMPUTERNAME").ok()
        .or_else(|| output("/usr/sbin/scutil", &["--get", "ComputerName"]))
        .map(|name| name.trim().to_owned()).filter(|name| !name.is_empty())
        .unwrap_or_else(|| "Your Mac".into())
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
}
