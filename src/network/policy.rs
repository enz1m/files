// Read-only network trust assessment and Settings deep-link handoff.

use iced::window::ActivationToken;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

const SYSTEM1_NAME: &str = "dev.enzim.System1";
const SYSTEM1_PATH: &str = "/dev/enzim/System1";
const FIREWALLD_NAME: &str = "org.fedoraproject.FirewallD1";
const SETTINGS_NAME: &str = "dev.enzim.Settings";
const SETTINGS_PATH: &str = "/dev/enzim/Settings";
const SETTINGS_NETWORK_URI: &str = "enzimos-settings:network";
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
// Settings may start from D-Bus activation and present its window first.
const SETTINGS_OPEN_TIMEOUT: Duration = Duration::from_secs(30);
const LAN_TYPES: [&str; 2] = ["802-11-wireless", "802-3-ethernet"];

// Read-only assessment of whether local network discovery is restricted by the
// host's network-trust policy.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum NetworkTrustStatus {
    // At least one active LAN connection is known untrusted under an active
    // firewall policy that blocks multicast discovery.
    Untrusted {
        connection: Option<String>,
    },
    // At least one active LAN connection is explicitly trusted.
    Trusted,
    // Policy could not be determined (other distro, firewalld inactive,
    // sandboxed without system-bus access, or no active LAN connection).
    #[default]
    Unknown,
}

impl NetworkTrustStatus {
    pub(crate) fn discovery_blocked(&self) -> bool {
        matches!(self, Self::Untrusted { .. })
    }

    pub(crate) fn empty_title(&self) -> &'static str {
        match self {
            Self::Untrusted { .. } => crate::i18n::tr("Network discovery is blocked"),
            Self::Trusted | Self::Unknown => crate::i18n::tr("No shares found"),
        }
    }

    pub(crate) fn empty_description(&self) -> String {
        match self {
            Self::Untrusted {
                connection: Some(name),
            } => format!(
                "“{name}” is set to Public, so automatic share discovery is blocked by the \
                 firewall. Switch this network to Trusted in Settings to find local shares, or \
                 connect directly by server address."
            ),
            Self::Untrusted { connection: None } => crate::i18n::tr(
                "This network is set to Public, so automatic share discovery is blocked by the \
                 firewall. Switch this network to Trusted in Settings to find local shares, or \
                 connect directly by server address.",
            )
            .to_owned(),
            Self::Trusted => crate::i18n::tr(
                "No network shares were advertised on this trusted network. You can still \
                 connect directly by server address.",
            )
            .to_owned(),
            Self::Unknown => crate::i18n::tr(
                "No network shares found on this network. Automatic discovery may be unavailable \
                 or restricted by your network or firewall; you can still connect directly by \
                 server address.",
            )
            .to_owned(),
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct DiscoveryContext {
    pub(crate) trust: NetworkTrustStatus,
    pub(crate) can_open_network_settings: bool,
}

pub(crate) trait NetworkContextProbe: Send + Sync {
    fn probe(&self) -> DiscoveryContext;
}

pub(crate) type NetworkContextProbeHandle = Arc<dyn NetworkContextProbe>;

pub(crate) trait SettingsOpener: Send + Sync {
    fn open_network_settings(&self, token: Option<ActivationToken>) -> Result<(), String>;
    /// Opens Settings' network share backup set-up with location `id` chosen.
    fn open_backup_share(&self, id: &str, token: Option<ActivationToken>) -> Result<(), String> {
        let _ = (id, token);
        Err(crate::i18n::tr("Could not open Backup Settings.").to_owned())
    }
}

pub(crate) type SettingsOpenerHandle = Arc<dyn SettingsOpener>;

struct DbusNetworkContextProbe;

impl NetworkContextProbe for DbusNetworkContextProbe {
    fn probe(&self) -> DiscoveryContext {
        if cfg!(test) {
            return DiscoveryContext::default();
        }
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return DiscoveryContext::default();
        };
        runtime.block_on(probe_dbus_context())
    }
}

struct DbusSettingsOpener;

impl SettingsOpener for DbusSettingsOpener {
    fn open_network_settings(&self, token: Option<ActivationToken>) -> Result<(), String> {
        if cfg!(test) {
            return Err("Settings is unavailable in tests".to_owned());
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| crate::i18n::tr("Could not open Network Settings.").to_owned())?;
        runtime.block_on(open_network_settings_dbus(token))
    }
    fn open_backup_share(&self, id: &str, token: Option<ActivationToken>) -> Result<(), String> {
        let unavailable = || crate::i18n::tr("Could not open Backup Settings.").to_owned();
        if cfg!(test)
            || id.is_empty()
            || id.len() > 64
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(unavailable());
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| unavailable())?;
        runtime
            .block_on(open_settings_uri(
                format!("enzimos-settings:backups/destination?share={id}"),
                token,
            ))
            .map_err(|()| unavailable())
    }
}

pub(crate) fn default_context_probe() -> NetworkContextProbeHandle {
    Arc::new(DbusNetworkContextProbe)
}

pub(crate) fn default_settings_opener() -> SettingsOpenerHandle {
    Arc::new(DbusSettingsOpener)
}

// Only active LAN connections (`802-11-wireless`, `802-3-ethernet`) determine
// whether local multicast share discovery is allowed or blocked.
pub(crate) fn parse_system1_network_trust(raw: &str) -> NetworkTrustStatus {
    let Ok(root) = serde_json::from_str::<serde_json::Value>(raw) else {
        return NetworkTrustStatus::Unknown;
    };
    let Some(connections) = root
        .get("result")
        .and_then(|result| result.get("connections"))
        .and_then(serde_json::Value::as_array)
    else {
        return NetworkTrustStatus::Unknown;
    };
    let mut active_lan_found = false;
    let mut first_untrusted_name: Option<String> = None;
    for row in connections.iter().take(256) {
        let active = row
            .get("active")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let kind = row
            .get("type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        if !active || !LAN_TYPES.contains(&kind) {
            continue;
        }
        active_lan_found = true;
        if row
            .get("trusted")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            return NetworkTrustStatus::Trusted;
        }
        if first_untrusted_name.is_none() {
            first_untrusted_name = row
                .get("name")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty() && !name.chars().any(char::is_control))
                .map(|name| name.chars().take(128).collect());
        }
    }
    if active_lan_found {
        NetworkTrustStatus::Untrusted {
            connection: first_untrusted_name,
        }
    } else {
        NetworkTrustStatus::Unknown
    }
}

async fn probe_dbus_context() -> DiscoveryContext {
    let (trust, can_open_network_settings) =
        tokio::join!(probe_network_trust(), detect_settings_service());
    DiscoveryContext {
        trust,
        can_open_network_settings,
    }
}

type FirewallBindings = HashMap<String, HashMap<String, Vec<String>>>;

async fn firewall_bindings(
    connection: &zbus::Connection,
    interface: &str,
    method: &str,
) -> Option<FirewallBindings> {
    let reply = tokio::time::timeout(
        PROBE_TIMEOUT,
        connection.call_method(
            Some(FIREWALLD_NAME),
            "/org/fedoraproject/FirewallD1",
            Some(interface),
            method,
            &(),
        ),
    )
    .await
    .ok()?
    .ok()?;
    reply.body().deserialize().ok()
}

fn active_network_trust(
    zones: &FirewallBindings,
    policies: &FirewallBindings,
) -> NetworkTrustStatus {
    let has_interfaces = |zone: &str| {
        zones
            .get(zone)
            .and_then(|bindings| bindings.get("interfaces"))
            .is_some_and(|interfaces| !interfaces.is_empty())
    };
    if policies.contains_key("enz-mdns-trust") && has_interfaces("enzimos-trusted") {
        NetworkTrustStatus::Trusted
    } else if policies.contains_key("enz-mdns-block") && has_interfaces("public") {
        NetworkTrustStatus::Untrusted { connection: None }
    } else {
        NetworkTrustStatus::Unknown
    }
}

async fn probe_network_trust() -> NetworkTrustStatus {
    let Ok(Ok(connection)) = tokio::time::timeout(PROBE_TIMEOUT, zbus::Connection::system()).await
    else {
        return NetworkTrustStatus::Unknown;
    };
    let Ok(bus) = zbus::fdo::DBusProxy::new(&connection).await else {
        return NetworkTrustStatus::Unknown;
    };
    let Ok(firewall) = zbus::names::BusName::try_from(FIREWALLD_NAME) else {
        return NetworkTrustStatus::Unknown;
    };
    if !matches!(
        tokio::time::timeout(PROBE_TIMEOUT, bus.name_has_owner(firewall)).await,
        Ok(Ok(true))
    ) {
        return NetworkTrustStatus::Unknown;
    }
    let (zones, policies) = tokio::join!(
        firewall_bindings(
            &connection,
            "org.fedoraproject.FirewallD1.zone",
            "getActiveZones"
        ),
        firewall_bindings(
            &connection,
            "org.fedoraproject.FirewallD1.policy",
            "getActivePolicies"
        ),
    );
    let (Some(zones), Some(policies)) = (zones, policies) else {
        return NetworkTrustStatus::Unknown;
    };
    let trust = active_network_trust(&zones, &policies);
    if trust.discovery_blocked()
        && let name @ NetworkTrustStatus::Untrusted {
            connection: Some(_),
        } = probe_system1_trust(&connection).await
    {
        return name;
    }
    trust
}

async fn probe_system1_trust(connection: &zbus::Connection) -> NetworkTrustStatus {
    let body = r#"{"schema":1,"query":"network-trust"}"#;
    let Ok(Ok(reply)) = tokio::time::timeout(
        PROBE_TIMEOUT,
        connection.call_method(
            Some(SYSTEM1_NAME),
            SYSTEM1_PATH,
            Some(SYSTEM1_NAME),
            "Query",
            &(body,),
        ),
    )
    .await
    else {
        return NetworkTrustStatus::Unknown;
    };
    let Ok(text) = reply.body().deserialize::<String>() else {
        return NetworkTrustStatus::Unknown;
    };
    parse_system1_network_trust(&text)
}

async fn detect_settings_service() -> bool {
    let Ok(Ok(connection)) = tokio::time::timeout(PROBE_TIMEOUT, zbus::Connection::session()).await
    else {
        return false;
    };
    let Ok(bus) = zbus::fdo::DBusProxy::new(&connection).await else {
        return false;
    };
    let Ok(name) = zbus::names::BusName::try_from(SETTINGS_NAME) else {
        return false;
    };
    if tokio::time::timeout(PROBE_TIMEOUT, bus.name_has_owner(name))
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(false)
    {
        return true;
    }
    tokio::time::timeout(PROBE_TIMEOUT, bus.list_activatable_names())
        .await
        .ok()
        .and_then(Result::ok)
        .is_some_and(|names| names.iter().any(|known| known.as_str() == SETTINGS_NAME))
}

async fn open_settings_uri(uri: String, token: Option<ActivationToken>) -> Result<(), ()> {
    let connection = tokio::time::timeout(SETTINGS_OPEN_TIMEOUT, zbus::Connection::session())
        .await
        .map_err(drop)?
        .map_err(drop)?;
    let mut platform = HashMap::<&str, zbus::zvariant::Value<'_>>::new();
    if let Some(token) = &token {
        if let Some(value) = token.xdg_activation_token() {
            platform.insert("activation-token", value.into());
        }
        if let Some(value) = token.desktop_startup_id() {
            platform.insert("desktop-startup-id", value.into());
        }
    }
    tokio::time::timeout(
        SETTINGS_OPEN_TIMEOUT,
        connection.call_method(
            Some(SETTINGS_NAME),
            SETTINGS_PATH,
            Some("org.freedesktop.Application"),
            "Open",
            &(&[uri.as_str()][..], platform),
        ),
    )
    .await
    .map_err(drop)?
    .map(drop)
    .map_err(drop)
}

async fn open_network_settings_dbus(token: Option<ActivationToken>) -> Result<(), String> {
    let connection = tokio::time::timeout(OPEN_TIMEOUT, zbus::Connection::session())
        .await
        .map_err(|_| crate::i18n::tr("Could not reach Network Settings.").to_owned())?
        .map_err(|_| crate::i18n::tr("Could not reach Network Settings.").to_owned())?;
    let uris = [SETTINGS_NETWORK_URI];
    let mut platform = HashMap::<&str, zbus::zvariant::Value<'_>>::new();
    if let Some(token) = &token {
        if let Some(value) = token.xdg_activation_token() {
            platform.insert("activation-token", value.into());
        }
        if let Some(value) = token.desktop_startup_id() {
            platform.insert("desktop-startup-id", value.into());
        }
    }
    tokio::time::timeout(
        OPEN_TIMEOUT,
        connection.call_method(
            Some(SETTINGS_NAME),
            SETTINGS_PATH,
            Some("org.freedesktop.Application"),
            "Open",
            &(&uris[..], platform),
        ),
    )
    .await
    .map_err(|_| crate::i18n::tr("Network Settings did not respond in time.").to_owned())?
    .map(drop)
    .map_err(|_| crate::i18n::tr("Could not open Network Settings.").to_owned())
}
