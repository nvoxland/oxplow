//! Who a request is from, and which event sockets are open for whom.
//!
//! Two roles. The **owner** holds the token the host was started with (the
//! app's per-run token on stdin, or a headless host's), and is good only on
//! the loopback listener and on the owner socket (`host.sock`, mode 0600, for
//! the CLI). A **device** holds the token it got at pairing, good on every
//! listener. They are roles, not a wall: a paired device can open a terminal
//! on the host's machine.
//!
//! The host, not the page, says which device a request is from: a device's
//! requests carry its record's id, whatever the page sent.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use oxplow_domain::{DeviceId, DeviceKind};
use serde::Serialize;

use crate::devices::{Devices, PairRequests, PairedDevice};

/// The close code a page's socket gets when the host ends (the app quit).
pub const HOST_ENDING_CLOSE_CODE: u16 = 4002;
/// The close code a page's socket gets when its device was removed.
pub const DEVICE_REMOVED_CLOSE_CODE: u16 = 4003;
/// The close code a page's socket on the listener for other devices gets
/// when other devices were turned off here, or that listener moved.
pub const OTHER_DEVICES_OFF_CLOSE_CODE: u16 = 4004;

/// The listener a request came in on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listener {
    /// `--bind`: this machine (the Mac app's windows).
    Loopback,
    /// `--public-bind`: other devices.
    Public,
    /// `host.sock`: the CLI, the owner by file permission.
    OwnerSocket,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Caller {
    Owner,
    Device(PairedDevice),
}

/// The host's secrets and who holds them, shared by every listener.
pub struct Access {
    owner_token: String,
    pub devices: Devices,
    /// The devices asking to pair, until the owner types their codes.
    pub pairing: Mutex<PairRequests>,

    pub tunnels: Tunnels,
    /// The listener for other devices: listening where, or why not.
    pub public: Mutex<PublicListener>,
    /// "Allow other devices": saved, and what this run's flags put over it.
    pub other_devices: crate::other_devices::OtherDevices,
    /// The listener for other devices, once `serve` has made it: a saved
    /// change applies to it at once.
    pub public_server: std::sync::OnceLock<Arc<crate::public::PublicServer>>,
    /// Moves at each change a Devices page shows: a pairing, a code, a
    /// rename or removal, a device's socket opening or closing, the
    /// settings or the listener for other devices (`/host/changes`).
    changes: tokio::sync::watch::Sender<u64>,
}

/// The state of the listener for other devices (`serve --public-bind`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, serde::Deserialize, specta::Type)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PublicListener {
    /// None was asked for: this machine only.
    #[default]
    Off,
    Listening {
        /// The listener's address (`https://<ip>:<port>`).
        url: String,
        /// The names it answers to besides the address (this machine's
        /// `.local` name among them), on the same port.
        #[serde(default)]
        names: Vec<String>,
    },
    /// Asked for, and left out: the bind or the certificate failed.
    Failed { error: String },
}

impl Access {
    pub fn new(
        owner_token: String,
        db: Arc<crate::db::HostDb>,
        overrides: oxplow_host_access::settings::Overrides,
    ) -> Arc<Self> {
        Arc::new(Self {
            owner_token,
            devices: Devices::new(db.clone()),
            other_devices: crate::other_devices::OtherDevices::new(db, overrides),
            public_server: std::sync::OnceLock::new(),
            changes: tokio::sync::watch::channel(0).0,
            pairing: Mutex::new(PairRequests::default()),
            tunnels: Tunnels::default(),
            public: Mutex::new(PublicListener::Off),
        })
    }

    /// Something a Devices page shows changed.
    pub fn changed(&self) {
        self.changes.send_modify(|n| *n += 1);
    }

    /// How many changes there have been, and a watch on the next.
    pub fn changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.changes.subscribe()
    }

    /// Who `token`, on `listener`, is.
    pub fn caller(&self, listener: Listener, token: Option<&str>) -> Option<Caller> {
        if listener == Listener::OwnerSocket {
            return Some(Caller::Owner);
        }
        let token = token?;
        if listener == Listener::Loopback && crate::api::same_secret(token, &self.owner_token) {
            return Some(Caller::Owner);
        }
        self.devices.who(token).map(Caller::Device)
    }
}

/// A device with an open event socket now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct Connected {
    pub device: String,
    pub name: String,
    pub kind: Option<DeviceKind>,
}

struct Open {
    connected: Connected,
    /// The listener it came in on.
    listener: Listener,
    close: tokio::sync::watch::Sender<Option<u16>>,
}

/// The open event tunnels, by device.
#[derive(Default)]
pub struct Tunnels {
    open: Mutex<HashMap<u64, Open>>,
    next: AtomicU64,
}

/// One open tunnel; dropping it forgets it. `closed` says when the host
/// closes it, and with which code.
pub struct TunnelLease {
    id: u64,
    access: Arc<Access>,
    pub closed: tokio::sync::watch::Receiver<Option<u16>>,
}

impl Drop for TunnelLease {
    fn drop(&mut self) {
        self.access.tunnels.lock().remove(&self.id);
        self.access.changed();
    }
}

impl Tunnels {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Open>> {
        self.open.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Every device with an open socket, once each.
    pub fn connected(&self) -> Vec<Connected> {
        let mut seen: Vec<Connected> = Vec::new();
        for open in self.lock().values() {
            if !seen.iter().any(|c| c.device == open.connected.device) {
                seen.push(open.connected.clone());
            }
        }
        seen.sort_by(|a, b| a.name.cmp(&b.name));
        seen
    }

    /// Close `device`'s sockets with `code`.
    pub fn close_device(&self, device: &DeviceId, code: u16) {
        for open in self.lock().values() {
            if open.connected.device == device.as_str() {
                let _ = open.close.send(Some(code));
            }
        }
    }

    /// Close the sockets that came in on `listener` with `code`.
    pub fn close_listener(&self, listener: Listener, code: u16) {
        for open in self.lock().values() {
            if open.listener == listener {
                let _ = open.close.send(Some(code));
            }
        }
    }

    /// Close every socket with `code` (the host is ending).
    pub fn close_all(&self, code: u16) {
        for open in self.lock().values() {
            let _ = open.close.send(Some(code));
        }
    }
}

impl Access {
    /// A socket opens for `connected`.
    pub fn open_tunnel(self: &Arc<Self>, connected: Connected, listener: Listener) -> TunnelLease {
        let (close, closed) = tokio::sync::watch::channel(None);
        let id = self.tunnels.next.fetch_add(1, Ordering::Relaxed);
        self.tunnels.lock().insert(
            id,
            Open {
                connected,
                listener,
                close,
            },
        );
        self.changed();
        TunnelLease {
            id,
            access: self.clone(),
            closed,
        }
    }

    /// `device` holds `project`, unless it was removed meanwhile (the request
    /// passed its token check before `remove_device` ran): then the hold is
    /// let go again and the answer is `None`.
    pub fn hold_for(
        &self,
        host: &crate::host::Host,
        device: &PairedDevice,
        project: &str,
    ) -> Result<Option<crate::host::ProjectView>, crate::host::HostError> {
        let view = host.add_hold(device.id.as_str(), project)?;
        if self.devices.list().iter().any(|d| d.id == device.id) {
            return Ok(Some(view));
        }
        host.release_hold(device.id.as_str(), project)?;
        Ok(None)
    }

    /// Forget `device`: its token goes, its holds are released and its
    /// sockets close (the page forgets its token and asks to pair again).
    pub fn remove_device(
        &self,
        host: &crate::host::Host,
        device: &DeviceId,
    ) -> Result<PairedDevice, crate::devices::DevicesError> {
        let removed = self.devices.remove(device)?;
        for hold in host.holds() {
            if hold.device == device.as_str() {
                if let Err(e) = host.release_hold(&hold.device, &hold.project) {
                    tracing::warn!(device = %device, project = %hold.project, error = %e, "could not release a removed device's hold");
                }
            }
        }
        self.tunnels.close_device(device, DEVICE_REMOVED_CLOSE_CODE);
        self.changed();
        tracing::info!(device = %device, name = %removed.name, "a device was removed");
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn access() -> (tempfile::TempDir, Arc<Access>) {
        let home = tempfile::tempdir().unwrap();
        let db = crate::db::HostDb::open(home.path()).unwrap();
        (
            home,
            Access::new("owner-secret".into(), db, Default::default()),
        )
    }

    /// A hold that was in flight when its device was removed lands after the
    /// removal released the device's holds: it is let go again.
    #[test]
    fn a_hold_of_a_device_removed_meanwhile_is_let_go() {
        let fx = crate::host::tests::Fixture::new("sleep 30");
        let id = fx.project("alpha");
        let access = Access::new("owner".into(), fx.db.clone(), Default::default());
        let (tablet, _) = access.devices.pair("Tab S9", DeviceKind::Tablet).unwrap();
        access.remove_device(&fx.host, &tablet.id).unwrap();
        // The request had passed its token check before the removal.
        let held = access.hold_for(&fx.host, &tablet, &id).unwrap();
        assert_eq!(held, None);
        assert!(fx.host.holds().is_empty());
    }

    #[test]
    fn the_owner_token_is_good_only_on_loopback_and_a_device_token_everywhere() {
        let (_home, access) = access();
        let (tablet, token) = access.devices.pair("Tab S9", DeviceKind::Tablet).unwrap();
        assert_eq!(
            access.caller(Listener::Loopback, Some("owner-secret")),
            Some(Caller::Owner)
        );
        assert_eq!(access.caller(Listener::Public, Some("owner-secret")), None);
        for listener in [Listener::Loopback, Listener::Public] {
            assert_eq!(
                access.caller(listener, Some(&token)),
                Some(Caller::Device(tablet.clone()))
            );
            assert_eq!(access.caller(listener, None), None);
            assert_eq!(access.caller(listener, Some("nope")), None);
        }
        assert_eq!(
            access.caller(Listener::OwnerSocket, None),
            Some(Caller::Owner),
            "the socket's file mode is the check"
        );
    }

    #[test]
    fn open_sockets_say_who_is_connected_and_close_by_device() {
        let (_home, access) = access();
        let (tablet, _) = access.devices.pair("Tab S9", DeviceKind::Tablet).unwrap();
        let tab = |name: &str, id: &str| Connected {
            device: id.into(),
            name: name.into(),
            kind: Some(DeviceKind::Tablet),
        };
        let first = access.open_tunnel(tab("Tab S9", tablet.id.as_str()), Listener::Public);
        let second = access.open_tunnel(tab("Tab S9", tablet.id.as_str()), Listener::Loopback);
        let mac = access.open_tunnel(tab("Mac", "dev-mac"), Listener::Loopback);
        assert_eq!(access.tunnels.connected().len(), 2, "one entry per device");

        access
            .tunnels
            .close_device(&tablet.id, DEVICE_REMOVED_CLOSE_CODE);
        assert_eq!(*first.closed.borrow(), Some(DEVICE_REMOVED_CLOSE_CODE));
        assert_eq!(*second.closed.borrow(), Some(DEVICE_REMOVED_CLOSE_CODE));
        assert_eq!(*mac.closed.borrow(), None);
        drop((first, second));
        assert_eq!(access.tunnels.connected(), vec![tab("Mac", "dev-mac")]);
        access.tunnels.close_all(HOST_ENDING_CLOSE_CODE);
        assert_eq!(*mac.closed.borrow(), Some(HOST_ENDING_CLOSE_CODE));
    }

    /// Other devices turned off: the sockets that came in on their listener
    /// close, and this machine's stay.
    #[test]
    fn turning_other_devices_off_closes_only_their_listeners_sockets() {
        let (_home, access) = access();
        let tab = |id: &str| Connected {
            device: id.into(),
            name: id.into(),
            kind: Some(DeviceKind::Tablet),
        };
        let away = access.open_tunnel(tab("dev-tab"), Listener::Public);
        let here = access.open_tunnel(tab("dev-mac"), Listener::Loopback);
        access
            .tunnels
            .close_listener(Listener::Public, OTHER_DEVICES_OFF_CLOSE_CODE);
        assert_eq!(*away.closed.borrow(), Some(OTHER_DEVICES_OFF_CLOSE_CODE));
        assert_eq!(*here.closed.borrow(), None);
    }
}
