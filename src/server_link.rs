// Per-share protection and pool status from enzimOS Server Link
// (`dev.enzim.ServerLink1` on the session bus).
//
// Files reads the cached server list, listens for `Changed` signals, and
// modestly refreshes share protection metadata so the sidebar, folder header,
// Details pane, and Properties dialog reflect live pool state. When Server
// Link is absent, a server is offline, or an older server does not expose
// share protection metadata, Files degrades quietly without errors.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use iced::futures::{SinkExt, StreamExt};
use serde::Deserialize;

use crate::desktop_storage::Location;

const NAME: &str = "dev.enzim.ServerLink1";
const PATH: &str = "/dev/enzim/ServerLink1";
const INTERFACE: &str = "dev.enzim.ServerLink1";
const POLL_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SharePoolKind {
    Smart,
    Zfs,
    Btrfs,
    Array,
    Import,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ShareProtectionLevel {
    SuperSafe,
    Protected,
    Unprotected,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ShareLayoutKind {
    SmartSafe,
    SmartSuperSafe,
    SmartParity,
    SmartFastMirror,
    SmartFast,
    SmartUnsafe,
    ZfsMirror,
    ZfsRaidz1,
    ZfsRaidz2,
    ZfsRaidz3,
    ZfsSingle,
    BtrfsMirror,
    BtrfsSingle,
    ArraySnapraid,
    ArrayIndependent,
    Imported,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ShareHealth {
    #[default]
    Healthy,
    Degraded,
    Rebuilding,
    Offline,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ShareAccessState {
    #[default]
    Editable,
    ReadOnly,
    ReadOnlyRenewalRequired,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct ShareProtection {
    pub(crate) share: String,
    pub(crate) display_name: String,
    pub(crate) pool_name: Option<String>,
    pub(crate) pool_kind: SharePoolKind,
    pub(crate) level: ShareProtectionLevel,
    pub(crate) layout: ShareLayoutKind,
    pub(crate) failures_tolerated: u8,
    pub(crate) health: ShareHealth,
    pub(crate) rebuild_progress: Option<String>,
    pub(crate) access: ShareAccessState,
    pub(crate) renewal_reason: Option<String>,
    pub(crate) previous_versions: bool,
    pub(crate) snapshot_count: Option<u32>,
    pub(crate) backup_configured: bool,
    pub(crate) last_backup_at: Option<i64>,
    pub(crate) free_bytes: Option<u64>,
    pub(crate) total_bytes: Option<u64>,
    pub(crate) encrypted: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct ServerSnapshot {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) host: String,
    pub(crate) online: bool,
    pub(crate) removed: bool,
    pub(crate) share_protections: Vec<ShareProtection>,
}

pub(crate) fn parse_servers(json: &str) -> Vec<ServerSnapshot> {
    serde_json::from_str(json).unwrap_or_default()
}

/// Watches `dev.enzim.ServerLink1` on the session bus for share protection
/// updates, falling back silently when Server Link is not installed.
pub(crate) fn subscription() -> iced::Subscription<Vec<ServerSnapshot>> {
    if cfg!(test) {
        return iced::Subscription::none();
    }
    iced::Subscription::run(|| {
        iced::stream::channel(
            8,
            |mut output: iced::futures::channel::mpsc::Sender<Vec<ServerSnapshot>>| async move {
                let Ok(connection) = zbus::Connection::session().await else {
                    std::future::pending::<()>().await;
                    return;
                };
                if !service_present(&connection).await {
                    std::future::pending::<()>().await;
                    return;
                }
                let Ok(proxy) = zbus::Proxy::new(&connection, NAME, PATH, INTERFACE).await else {
                    std::future::pending::<()>().await;
                    return;
                };
                let mut last: Option<Vec<ServerSnapshot>> = None;
                let initial = fetch_list(&proxy, true).await;
                if let Some(servers) = initial {
                    last = Some(servers.clone());
                    let _ = output.send(servers).await;
                }
                let mut changed = proxy.receive_signal("Changed").await.ok();
                let mut tick = tokio::time::interval(POLL_INTERVAL);
                tick.tick().await;
                loop {
                    let trigger_refresh = match changed.as_mut() {
                        Some(stream) => {
                            tokio::select! {
                                sig = stream.next() => {
                                    if sig.is_none() {
                                        changed = None;
                                    }
                                    false
                                }
                                _ = tick.tick() => true,
                            }
                        }
                        None => {
                            tick.tick().await;
                            true
                        }
                    };
                    if let Some(servers) = fetch_list(&proxy, trigger_refresh).await
                        && last.as_ref() != Some(&servers)
                    {
                        last = Some(servers.clone());
                        let _ = output.send(servers).await;
                    }
                }
            },
        )
    })
}

/// Triggers one on-demand refresh from `dev.enzim.ServerLink1` when opening a
/// server share. Returns `None` when Server Link is unavailable.
pub(crate) async fn refresh_once() -> Option<Vec<ServerSnapshot>> {
    if cfg!(test) {
        return None;
    }
    let connection = zbus::Connection::session().await.ok()?;
    if !service_present(&connection).await {
        return None;
    }
    let proxy = zbus::Proxy::new(&connection, NAME, PATH, INTERFACE)
        .await
        .ok()?;
    fetch_list(&proxy, true).await
}

async fn service_present(connection: &zbus::Connection) -> bool {
    let Ok(bus) = zbus::fdo::DBusProxy::new(connection).await else {
        return false;
    };
    let Ok(name) = zbus::names::BusName::try_from(NAME) else {
        return false;
    };
    if bus.name_has_owner(name).await.unwrap_or(false) {
        return true;
    }
    bus.list_activatable_names()
        .await
        .is_ok_and(|names| names.iter().any(|n| n.as_str() == NAME))
}

async fn fetch_list(proxy: &zbus::Proxy<'_>, refresh: bool) -> Option<Vec<ServerSnapshot>> {
    if refresh && let Ok(text) = proxy.call::<_, _, String>("RefreshShares", &()).await {
        return Some(parse_servers(&text));
    }
    let text: String = proxy.call("List", &()).await.ok()?;
    Some(parse_servers(&text))
}

/// Extracts `(host, share_name)` from an `smb://[user@]host[:port]/share[/...]` URI.
pub(crate) fn smb_host_and_share(uri: &str) -> Option<(String, String)> {
    let rest = uri.strip_prefix("smb://")?;
    let (authority, path) = rest.split_once('/')?;
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    let host = if let Some(bracketed) = host_port.strip_prefix('[') {
        bracketed.split_once(']')?.0
    } else {
        host_port.split_once(':').map_or(host_port, |(h, _)| h)
    };
    let share = path.split('/').next().filter(|s| !s.is_empty())?;
    let decoded = percent_encoding::percent_decode_str(share)
        .decode_utf8()
        .ok()?
        .into_owned();
    Some((host.to_owned(), decoded))
}

/// Resolves the paired server and share protection metadata for a sidebar
/// storage `Location`, if it belongs to a paired enzimOS Server.
pub(crate) fn for_location<'a>(
    servers: &'a [ServerSnapshot],
    location: &Location,
) -> Option<(&'a ServerSnapshot, &'a ShareProtection)> {
    let service = location.service.as_ref()?;
    let group = service.group.as_deref()?;
    let uri_parts = service.uri.as_deref().and_then(smb_host_and_share);
    let server = servers.iter().filter(|s| !s.removed).find(|s| {
        s.name.eq_ignore_ascii_case(group)
            || uri_parts
                .as_ref()
                .is_some_and(|(host, _)| s.host.eq_ignore_ascii_case(host))
    })?;
    if let Some((_, share_name)) = &uri_parts
        && let Some(found) = server
            .share_protections
            .iter()
            .find(|p| p.share.eq_ignore_ascii_case(share_name))
    {
        return Some((server, found));
    }
    let found = server.share_protections.iter().find(|p| {
        p.display_name.eq_ignore_ascii_case(&location.name)
            || location
                .name
                .strip_suffix(&format!(" on {}", server.name))
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(&p.display_name))
    })?;
    Some((server, found))
}

/// Resolves the paired server and share protection metadata for the directory
/// or file at `path`, if `path` is inside a mounted server share.
pub(crate) fn for_path<'a>(
    servers: &'a [ServerSnapshot],
    locations: &[Location],
    path: &Path,
) -> Option<(&'a ServerSnapshot, &'a ShareProtection)> {
    let location = locations
        .iter()
        .filter(|loc| loc.contains(path))
        .max_by_key(|loc| loc.mount.as_ref().map_or(0, |m| m.as_os_str().len()))?;
    for_location(servers, location)
}

/// Lucide icon name for a share's protection and health state.
pub(crate) fn protection_icon(share: &ShareProtection) -> &'static str {
    match share.health {
        ShareHealth::Offline => "cloud-off",
        ShareHealth::Rebuilding => "refresh-cw",
        ShareHealth::Degraded => "shield-alert",
        ShareHealth::Healthy => match share.level {
            ShareProtectionLevel::SuperSafe | ShareProtectionLevel::Protected => "shield-check",
            ShareProtectionLevel::Unprotected => "shield-off",
            ShareProtectionLevel::Unknown => "shield",
        },
    }
}

/// Plain-language protection level label.
pub(crate) fn protection_label(share: &ShareProtection) -> String {
    match share.layout {
        ShareLayoutKind::SmartSuperSafe => {
            if share.failures_tolerated > 2 {
                crate::i18n::format(
                    "files-server-super-safe-survives-n",
                    &[("count", share.failures_tolerated.to_string())],
                )
            } else if share.failures_tolerated == 2 {
                crate::i18n::tr("Super safe: survives 2 disk failures").to_owned()
            } else if share.failures_tolerated == 1 {
                crate::i18n::tr("Super safe: survives 1 disk failure").to_owned()
            } else {
                crate::i18n::tr("Super safe").to_owned()
            }
        }
        ShareLayoutKind::SmartSafe | ShareLayoutKind::SmartParity => {
            if share.failures_tolerated >= 2 {
                crate::i18n::format(
                    "files-server-protected-survives-n",
                    &[("count", share.failures_tolerated.to_string())],
                )
            } else if share.failures_tolerated == 1 {
                crate::i18n::tr("Protected: survives 1 disk failure").to_owned()
            } else {
                crate::i18n::tr("Protected").to_owned()
            }
        }
        ShareLayoutKind::SmartFastMirror => {
            if share.failures_tolerated >= 2 {
                crate::i18n::format(
                    "files-server-fast-mirror-survives-n",
                    &[("count", share.failures_tolerated.to_string())],
                )
            } else if share.failures_tolerated == 1 {
                crate::i18n::tr("Fast mirror: survives 1 disk failure").to_owned()
            } else {
                crate::i18n::tr("Fast mirror").to_owned()
            }
        }
        ShareLayoutKind::SmartFast => crate::i18n::tr("Fast: not protected").to_owned(),
        ShareLayoutKind::SmartUnsafe
        | ShareLayoutKind::ZfsSingle
        | ShareLayoutKind::BtrfsSingle => crate::i18n::tr("Single disk: not protected").to_owned(),
        ShareLayoutKind::ZfsMirror | ShareLayoutKind::BtrfsMirror => {
            if share.failures_tolerated >= 2 {
                crate::i18n::format(
                    "files-server-mirrored-survives-n",
                    &[("count", share.failures_tolerated.to_string())],
                )
            } else {
                crate::i18n::tr("Mirrored: survives 1 disk failure").to_owned()
            }
        }
        ShareLayoutKind::ZfsRaidz1 => crate::i18n::tr("RAIDZ1: survives 1 disk failure").to_owned(),
        ShareLayoutKind::ZfsRaidz2 => {
            crate::i18n::tr("RAIDZ2: survives 2 disk failures").to_owned()
        }
        ShareLayoutKind::ZfsRaidz3 => {
            crate::i18n::tr("RAIDZ3: survives 3 disk failures").to_owned()
        }
        ShareLayoutKind::ArraySnapraid => crate::i18n::tr("Protected: SnapRAID parity").to_owned(),
        ShareLayoutKind::ArrayIndependent => crate::i18n::tr("Array: not protected").to_owned(),
        ShareLayoutKind::Imported => crate::i18n::tr("Imported storage").to_owned(),
        ShareLayoutKind::Unknown => crate::i18n::tr("Protection unknown").to_owned(),
    }
}

/// Short warning label when the backing pool is degraded, rebuilding, or offline.
pub(crate) fn health_warning(share: &ShareProtection) -> Option<String> {
    match share.health {
        ShareHealth::Healthy => None,
        ShareHealth::Degraded => Some(crate::i18n::tr("Pool degraded").to_owned()),
        ShareHealth::Rebuilding => match share.rebuild_progress.as_deref() {
            Some(progress) if !progress.is_empty() => Some(crate::i18n::format(
                "files-server-rebuilding-progress",
                &[("progress", progress.to_owned())],
            )),
            _ => Some(crate::i18n::tr("Rebuilding pool").to_owned()),
        },
        ShareHealth::Offline => Some(crate::i18n::tr("Pool offline").to_owned()),
    }
}

pub(crate) fn health_label(share: &ShareProtection) -> String {
    health_warning(share).unwrap_or_else(|| crate::i18n::tr("Healthy").to_owned())
}

/// Plain-language access label (editable, read-only, or read-only pending owner renewal).
pub(crate) fn access_label(share: &ShareProtection) -> String {
    match share.access {
        ShareAccessState::Editable => crate::i18n::tr("Editable").to_owned(),
        ShareAccessState::ReadOnly => crate::i18n::tr("Read-only").to_owned(),
        ShareAccessState::ReadOnlyRenewalRequired => {
            crate::i18n::tr("Read-only until the owner renews access").to_owned()
        }
    }
}

/// Optional explanation of why editing was paused until the owner renews access.
pub(crate) fn renewal_detail(reason: Option<&str>) -> Option<&'static str> {
    match reason? {
        "memberLoss" => Some(crate::i18n::tr("Pool experienced a disk incident")),
        "uncleanRestart" => Some(crate::i18n::tr("Server restarted while editing was active")),
        "quarantine" => Some(crate::i18n::tr("Pool was quarantined after a fault")),
        "accessChanged" => Some(crate::i18n::tr("Account access changed")),
        "poolChanged" => Some(crate::i18n::tr("Pool membership changed")),
        _ => None,
    }
}

/// Snapshot / Previous Versions availability label.
pub(crate) fn snapshots_label(share: &ShareProtection) -> String {
    if !share.previous_versions {
        return crate::i18n::tr("Not exposed").to_owned();
    }
    match share.snapshot_count {
        Some(count) if count > 0 => crate::i18n::format(
            "files-server-previous-versions-count",
            &[("count", count.to_string())],
        ),
        _ => crate::i18n::tr("Previous versions available").to_owned(),
    }
}

/// Compact badge text for Previous Versions in the folder header, if exposed.
pub(crate) fn snapshots_badge(share: &ShareProtection) -> Option<String> {
    if !share.previous_versions {
        return None;
    }
    Some(match share.snapshot_count {
        Some(count) if count > 0 => crate::i18n::format(
            "files-server-previous-versions-count",
            &[("count", count.to_string())],
        ),
        _ => crate::i18n::tr("Previous versions").to_owned(),
    })
}

/// Backup status label (last backup relative time, scheduled, or not backed up).
pub(crate) fn backup_label(share: &ShareProtection) -> String {
    if let Some(ts) = share.last_backup_at {
        let time = format_backup_time(ts);
        return crate::i18n::format("files-server-backed-up-at", &[("time", time)]);
    }
    if share.backup_configured {
        return crate::i18n::tr("Backup scheduled").to_owned();
    }
    crate::i18n::tr("Not backed up").to_owned()
}

fn format_backup_time(unix_secs: i64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    format_backup_time_at(unix_secs, now)
}

fn format_backup_time_at(unix_secs: i64, now: i64) -> String {
    let age = now.saturating_sub(unix_secs);
    if age < 60 {
        return crate::i18n::tr("just now").to_owned();
    }
    if age < 3600 {
        let mins = age / 60;
        return crate::i18n::format("files-server-minutes-ago", &[("count", mins.to_string())]);
    }
    if age < 86_400 {
        let hours = age / 3600;
        return crate::i18n::format("files-server-hours-ago", &[("count", hours.to_string())]);
    }
    let days = age / 86_400;
    crate::i18n::format("files-server-days-ago", &[("count", days.to_string())])
}

pub(crate) fn free_space_short(share: &ShareProtection) -> Option<String> {
    let free = crate::services::format_bytes(share.free_bytes?);
    Some(crate::i18n::format(
        "files-server-free-space",
        &[("free", free)],
    ))
}

pub(crate) fn free_space_detailed(share: &ShareProtection) -> Option<String> {
    let free = crate::services::format_bytes(share.free_bytes?);
    if let Some(total) = share.total_bytes.filter(|&t| t > 0) {
        Some(crate::i18n::format(
            "files-server-free-of-total",
            &[
                ("free", free),
                ("total", crate::services::format_bytes(total)),
            ],
        ))
    } else {
        Some(crate::i18n::format(
            "files-server-free-space",
            &[("free", free)],
        ))
    }
}

pub(crate) fn encryption_label(share: &ShareProtection) -> &'static str {
    if share.encrypted {
        crate::i18n::tr("Encrypted")
    } else {
        crate::i18n::tr("Not encrypted")
    }
}

/// Concise accessible text alternative for the sidebar protection badge
/// (protection label plus any active health warning).
pub(crate) fn accessible_badge_label(server: &ServerSnapshot, share: &ShareProtection) -> String {
    let mut parts = vec![protection_label(share)];
    if let Some(warning) = health_warning(share) {
        parts.push(warning);
    }
    if !server.online {
        parts.push(crate::i18n::tr("Offline (cached)").to_owned());
    }
    parts.join(", ")
}

/// Multi-line plain-language tooltip summarizing every protection and status
/// attribute for a server share.
pub(crate) fn tooltip_text(server: &ServerSnapshot, share: &ShareProtection) -> String {
    let mut lines = Vec::new();
    lines.push(protection_label(share));
    if let Some(warning) = health_warning(share) {
        lines.push(warning);
    }
    if !server.online {
        lines.push(crate::i18n::tr("Server offline (cached status)").to_owned());
    }
    lines.push(access_label(share));
    if let Some(reason) = renewal_detail(share.renewal_reason.as_deref()) {
        lines.push(reason.to_owned());
    }
    if share.previous_versions {
        lines.push(snapshots_label(share));
    }
    lines.push(backup_label(share));
    if let Some(space) = free_space_detailed(share) {
        lines.push(space);
    }
    if share.encrypted {
        lines.push(crate::i18n::tr("Encrypted").to_owned());
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_storage::{Kind, ServiceItem};

    #[test]
    fn parses_smb_uri_and_matches_smart_and_classic_shares() {
        assert_eq!(
            smb_host_and_share("smb://alice@tower.local/sp-f123"),
            Some(("tower.local".into(), "sp-f123".into()))
        );
        assert_eq!(
            smb_host_and_share("smb://[fd00::1]:445/family/sub"),
            Some(("fd00::1".into(), "family".into()))
        );

        let servers = parse_servers(
            r#"[{
                "id": "srv1",
                "name": "tower",
                "host": "tower.local",
                "online": true,
                "shareProtections": [
                    {
                        "share": "sp-f123",
                        "displayName": "Photos",
                        "poolName": "HomePool",
                        "poolKind": "smart",
                        "level": "protected",
                        "layout": "smartSafe",
                        "failuresTolerated": 1,
                        "health": "degraded",
                        "access": "readOnlyRenewalRequired",
                        "renewalReason": "memberLoss",
                        "previousVersions": true,
                        "snapshotCount": 3,
                        "backupConfigured": false,
                        "freeBytes": 10737418240,
                        "totalBytes": 21474836480,
                        "encrypted": true
                    }
                ]
            }]"#,
        );
        assert_eq!(servers.len(), 1);
        let loc = Location {
            id: "mount1:net:1".into(),
            kind: Kind::Network,
            name: "Photos on tower".into(),
            mount: Some(std::path::PathBuf::from("/run/user/1000/net/sp-f123")),
            device: None,
            can_mount: false,
            can_unmount: true,
            can_eject: false,
            empty_media: false,
            read_only: false,
            disk_image: false,
            service: Some(ServiceItem {
                group: Some("tower".into()),
                uri: Some("smb://alice@tower.local/sp-f123".into()),
                ..ServiceItem::default()
            }),
        };
        let (server, share) = for_location(&servers, &loc).expect("share matched");
        assert_eq!(server.name, "tower");
        assert_eq!(share.display_name, "Photos");
        assert_eq!(share.health, ShareHealth::Degraded);
        assert_eq!(share.access, ShareAccessState::ReadOnlyRenewalRequired);
        let tip = tooltip_text(server, share);
        assert!(tip.contains("Protected: survives 1 disk failure"));
        assert!(tip.contains("Pool degraded"));
        assert!(tip.contains("Read-only until the owner renews access"));
        assert!(tip.contains("Encrypted"));
    }

    #[test]
    fn degrades_gracefully_for_older_server_without_protections() {
        let servers =
            parse_servers(r#"[{"id":"old","name":"legacy","host":"old.local","online":true}]"#);
        assert_eq!(servers.len(), 1);
        assert!(servers[0].share_protections.is_empty());
    }

    #[test]
    fn for_path_prefers_nested_mount_and_excludes_removed_servers() {
        let make_loc = |id: &str, name: &str, mount: &str, group: &str, uri: &str| Location {
            id: id.into(),
            kind: Kind::Network,
            name: name.into(),
            mount: Some(std::path::PathBuf::from(mount)),
            device: None,
            can_mount: false,
            can_unmount: true,
            can_eject: false,
            empty_media: false,
            read_only: false,
            disk_image: false,
            service: Some(ServiceItem {
                group: Some(group.into()),
                uri: Some(uri.into()),
                ..ServiceItem::default()
            }),
        };
        let parent = make_loc(
            "mount1:net:p",
            "root on tower",
            "/run/user/1000/net",
            "tower",
            "smb://alice@tower.local/root",
        );
        let child = make_loc(
            "mount1:net:c",
            "photos on tower",
            "/run/user/1000/net/photos",
            "tower",
            "smb://alice@tower.local/photos",
        );
        let removed_loc = make_loc(
            "mount1:net:r",
            "old on gone",
            "/run/user/1000/net/gone",
            "gone",
            "smb://alice@gone.local/old",
        );
        let locations = vec![parent, child, removed_loc.clone()];
        let servers = vec![
            ServerSnapshot {
                id: "s1".into(),
                name: "tower".into(),
                host: "tower.local".into(),
                online: true,
                removed: false,
                share_protections: vec![
                    ShareProtection {
                        share: "root".into(),
                        display_name: "root".into(),
                        layout: ShareLayoutKind::SmartFast,
                        ..ShareProtection::default()
                    },
                    ShareProtection {
                        share: "photos".into(),
                        display_name: "photos".into(),
                        layout: ShareLayoutKind::SmartSuperSafe,
                        failures_tolerated: 1,
                        health: ShareHealth::Degraded,
                        ..ShareProtection::default()
                    },
                ],
            },
            ServerSnapshot {
                id: "s2".into(),
                name: "gone".into(),
                host: "gone.local".into(),
                online: false,
                removed: true,
                share_protections: vec![ShareProtection {
                    share: "old".into(),
                    display_name: "old".into(),
                    ..ShareProtection::default()
                }],
            },
        ];

        // Nested mount wins over parent mount.
        let (_, matched) = for_path(
            &servers,
            &locations,
            Path::new("/run/user/1000/net/photos/2026/img.jpg"),
        )
        .expect("nested mount matched");
        assert_eq!(matched.share, "photos");

        // Removed server is skipped by both for_location and for_path.
        assert!(for_location(&servers, &removed_loc).is_none());
        assert!(for_path(&servers, &locations, Path::new("/run/user/1000/net/gone/a")).is_none());
    }

    #[test]
    fn formats_backup_times_and_degraded_protection_labels() {
        let strip_bidi = |s: String| s.replace(['\u{2068}', '\u{2069}'], "");
        let now = 1_700_000_000i64;
        assert_eq!(strip_bidi(format_backup_time_at(now - 30, now)), "just now");
        assert_eq!(
            strip_bidi(format_backup_time_at(now - 300, now)),
            "5 min ago"
        );
        assert_eq!(
            strip_bidi(format_backup_time_at(now - 7200, now)),
            "2 h ago"
        );
        assert_eq!(
            strip_bidi(format_backup_time_at(now - 172_800, now)),
            "2 d ago"
        );

        let super_deg = ShareProtection {
            layout: ShareLayoutKind::SmartSuperSafe,
            failures_tolerated: 1,
            health: ShareHealth::Degraded,
            ..ShareProtection::default()
        };
        assert_eq!(
            protection_label(&super_deg),
            "Super safe: survives 1 disk failure"
        );
        assert_eq!(health_warning(&super_deg).as_deref(), Some("Pool degraded"));

        let fm_deg = ShareProtection {
            layout: ShareLayoutKind::SmartFastMirror,
            failures_tolerated: 0,
            health: ShareHealth::Degraded,
            ..ShareProtection::default()
        };
        assert_eq!(protection_label(&fm_deg), "Fast mirror");

        let offline_srv = ServerSnapshot {
            online: false,
            ..ServerSnapshot::default()
        };
        let a11y = accessible_badge_label(&offline_srv, &super_deg);
        assert!(a11y.contains("Super safe: survives 1 disk failure"));
        assert!(a11y.contains("Pool degraded"));
        assert!(a11y.contains("Offline (cached)"));
    }
}
