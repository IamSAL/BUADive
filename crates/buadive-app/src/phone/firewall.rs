//! Whether Windows Firewall keeps phones on the same Wi-Fi away from Dive.
//!
//! Dive can't open the firewall itself without administrator rights. Windows asks the user when Dive first
//! listens, and never again: "Cancel", or any answer of a user who isn't an administrator, blocks Dive for good.
//! So Dive only looks, and says how to change it.

const TCP: i32 = 6;
const ANY: i32 = 256;

/// An enabled rule for incoming connections, as far as it matters here.
#[derive(Clone)]
struct Rule {
    allow: bool,
    /// Empty for every program.
    app: String,
    protocol: i32,
    /// Empty or `*` for all, else like `80,8000-8100`.
    ports: String,
    /// Bits of the kinds of network it is for.
    networks: i32,
    /// Only for some senders, services, store apps or adapters, so it may not be about phones and Dive.
    limited: bool,
}

/// How the firewall treats one kind of network.
#[derive(Clone, Copy)]
struct Shield {
    on: bool,
    /// Whatever the rules say.
    all: bool,
    /// Without a rule.
    open: bool,
    asks: bool,
}

impl Rule {
    fn fits(&self, app: &str, port: u16) -> bool {
        let ports = self.ports.split(',').map(str::trim).any(|part| match part.split_once('-') {
            Some((from, to)) => from.parse().is_ok_and(|from: u16| from <= port) && to.parse().is_ok_and(|to: u16| port <= to),
            None => part.is_empty() || part == "*" || part.parse() == Ok(port),
        });
        ports && matches!(self.protocol, TCP | ANY) && (self.app.is_empty() || self.app.to_lowercase() == app.to_lowercase())
    }
}

/// `network` is one bit. True only when phones surely can't get through, and Windows won't ask.
fn shut(shield: Shield, rules: &[Rule], network: i32, app: &str, port: u16) -> bool {
    let ours = |allow| rules.iter().any(|r| r.allow == allow && (allow || !r.limited) && r.networks & network != 0 && r.fits(app, port));
    shield.on && (shield.all || ours(false) || !(shield.open || shield.asks || ours(true)))
}

/// Whether a condition of a rule lets every phone on the same network through.
fn any(condition: &str) -> bool {
    ["", "*", "All", "LocalSubnet"].iter().any(|all| condition.eq_ignore_ascii_case(all))
}

fn advice(network: i32, all: bool) -> String {
    if all {
        return "Windows Firewall blocks every incoming connection on this network, even for allowed apps. Open the Start menu, search for \
            \"Windows Defender Firewall\", click Change notification settings, then clear \"Block all incoming connections\" for this network. \
            An administrator has to do this.".into();
    }
    let column = match network { 1 => "Domain", 2 => "Private", _ => "Public" };
    format!("Windows Firewall blocks Dive on this network. Open the Start menu, search for \"Allow an app through Windows Firewall\", \
        click Change settings, then tick BUA Dive and its {column} box. An administrator has to do this.")
}

/// Why phones can't reach `address`, if the firewall is the reason.
#[cfg(windows)]
pub(super) async fn problem(address: std::net::Ipv4Addr, port: u16) -> Option<String> {
    use parking_lot::Mutex;
    use std::time::{Duration, Instant};
    /// There can be hundreds of rules.
    const LOOK_AGAIN: Duration = Duration::from_secs(20);
    static LAST: Mutex<Option<(Instant, Option<String>)>> = Mutex::new(None);

    if address.is_loopback() { return None; }
    if let Some((at, found)) = &*LAST.lock() && at.elapsed() < LOOK_AGAIN { return found.clone(); }
    let found = tokio::task::spawn_blocking(move || system::look(port)).await.ok()?.unwrap_or_else(|e| {
        tracing::debug!("Windows Firewall can't be read: {e}");
        None
    });
    *LAST.lock() = Some((Instant::now(), found.clone()));
    found
}

#[cfg(windows)]
mod system {
    use super::{ANY, Rule, Shield, TCP, advice, any, shut};
    use windows::Win32::NetworkManagement::WindowsFirewall::{
        INetFwPolicy2, INetFwRule3, NET_FW_ACTION_ALLOW, NET_FW_MODIFY_STATE_GP_OVERRIDE, NET_FW_PROFILE_TYPE2, NET_FW_RULE_DIR_IN,
        NetFwPolicy2,
    };
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
    use windows::Win32::System::Ole::IEnumVARIANT;
    use windows::Win32::System::Variant::{VAR_CHANGE_FLAGS, VT_UNKNOWN, VariantChangeType};
    use windows::core::{IUnknown, Interface, Result, VARIANT};

    pub fn look(port: u16) -> Result<Option<String>> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            let found = read(port);
            CoUninitialize();
            found
        }
    }

    unsafe fn read(port: u16) -> Result<Option<String>> {
        unsafe {
            let app = std::env::current_exe()?.to_string_lossy().into_owned();
            let policy: INetFwPolicy2 = CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER)?;
            // The rules of a company aren't in the list below.
            if policy.LocalPolicyModifyState()? == NET_FW_MODIFY_STATE_GP_OVERRIDE { return Ok(None); }
            let active = policy.CurrentProfileTypes()?;
            let mut rules = Vec::new();
            let list: IEnumVARIANT = policy.Rules()?._NewEnum()?.cast()?;
            loop {
                let mut next = [VARIANT::default()];
                let mut got = 0;
                list.Next(&mut next, &mut got).ok()?;
                if got == 0 { break; }
                // They come as IDispatch, which this crate can't take out of a VARIANT.
                let mut plain = VARIANT::default();
                VariantChangeType(&mut plain, &next[0], VAR_CHANGE_FLAGS(0), VT_UNKNOWN)?;
                let rule: INetFwRule3 = IUnknown::try_from(&plain)?.cast()?;
                let protocol = rule.Protocol()?;
                // Others have no ports to ask for.
                if !matches!(protocol, TCP | ANY) || rule.Direction()? != NET_FW_RULE_DIR_IN || !rule.Enabled()?.as_bool() { continue; }
                rules.push(Rule {
                    allow: rule.Action()? == NET_FW_ACTION_ALLOW,
                    app: rule.ApplicationName()?.to_string(),
                    protocol,
                    ports: rule.LocalPorts()?.to_string(),
                    networks: rule.Profiles()?,
                    limited: !(any(&rule.RemoteAddresses()?.to_string()) && any(&rule.LocalAddresses()?.to_string())
                        && any(&rule.RemotePorts()?.to_string()) && any(&rule.InterfaceTypes()?.to_string())
                        && rule.Interfaces()?.is_empty() && rule.ServiceName()?.is_empty() && rule.LocalAppPackageId()?.is_empty()),
                });
            }
            // With several networks at once it isn't known which kind this one is, so all of them have to be shut.
            let mut blocked = None;
            for network in [1, 2, 4].into_iter().filter(|n| active & n != 0) {
                let kind = NET_FW_PROFILE_TYPE2(network);
                let shield = Shield {
                    on: policy.get_FirewallEnabled(kind)?.as_bool(),
                    all: policy.get_BlockAllInboundTraffic(kind)?.as_bool(),
                    open: policy.get_DefaultInboundAction(kind)? == NET_FW_ACTION_ALLOW,
                    asks: !policy.get_NotificationsDisabled(kind)?.as_bool(),
                };
                if !shut(shield, &rules, network, &app, port) { return Ok(None); }
                blocked = Some(advice(network, shield.all));
            }
            Ok(blocked)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: &str = r"C:\Program Files\BUA Dive\buadive.exe";
    const PRIVATE: i32 = 2;
    const PUBLIC: i32 = 4;

    #[test]
    fn the_firewall_is_only_blamed_when_it_surely_blocks_dive() {
        let usual = Shield { on: true, all: false, open: false, asks: true };
        let silent = Shield { asks: false, ..usual };
        let allow = Rule { allow: true, app: APP.to_lowercase(), protocol: TCP, ports: "*".into(), networks: PRIVATE, limited: false };
        let block = Rule { allow: false, ..allow.clone() };
        let shut = |shield, rules: &[Rule]| shut(shield, rules, PRIVATE, APP, 8789);

        assert!(!shut(usual, &[]), "Windows still asks");
        assert!(shut(silent, &[]));
        assert!(!shut(silent, std::slice::from_ref(&allow)));
        assert!(!shut(Shield { open: true, ..silent }, &[]));
        assert!(shut(usual, std::slice::from_ref(&block)), "the answer was Cancel");
        assert!(shut(usual, &[allow.clone(), block.clone()]), "blocking wins");
        assert!(!shut(usual, &[Rule { app: String::new(), protocol: ANY, limited: true, ..block.clone() }]), "one sender is blocked, not phones");
        assert!(!shut(silent, &[Rule { limited: true, ..allow.clone() }]));
        assert!(shut(Shield { all: true, ..usual }, std::slice::from_ref(&allow)));
        assert!(!shut(Shield { on: false, all: true, ..usual }, std::slice::from_ref(&block)));
        assert!(!shut(usual, &[Rule { networks: PUBLIC, ..block.clone() }]));
        assert!(!shut(usual, &[Rule { app: r"C:\other.exe".into(), ..block.clone() }]));
        assert!(!shut(usual, &[Rule { protocol: 17, ..block.clone() }]));
        assert!(!shut(usual, &[Rule { ports: "80, 9000-9100".into(), ..block.clone() }]));
        assert!(shut(usual, &[Rule { ports: "80,8000-9000".into(), app: String::new(), protocol: ANY, ..block }]));
    }

    #[test]
    fn a_rule_for_some_senders_is_not_for_every_phone() {
        assert!(["", "*", "All", "LocalSubnet"].into_iter().all(any));
        assert!(!["203.0.113.7/255.255.255.255", "Wireless,Lan", "*,10.0.0.1"].into_iter().any(any));
    }

    #[test]
    fn the_advice_names_the_box_that_helps() {
        assert!(advice(PRIVATE, false).contains("its Private box"));
        assert!(advice(PUBLIC, false).contains("its Public box"));
        assert!(advice(PUBLIC, true).contains("clear \"Block all incoming connections\" for"), "allowing Dive changes nothing then");
    }
}
