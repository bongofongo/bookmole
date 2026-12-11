//! A synced library's standing on its server and its devices: the library's status, renewing
//! its entitlement, listing, naming and removing devices, and a removed device rejoining.
//!
//! The server lists devices by key alone; their names are this library's own synced rows, in
//! `device_names`.

use std::collections::HashMap;

use fongo_sync_client::protocol::{DeviceId, MemberCheck};
use fongo_sync_client::{
    Credentials, DeviceList, Error as ClientError, Feature, Removal, Transport,
};

use super::http::HttpTransport;
use super::identity::{Identity, Registration, Stored};
use super::session::{SyncError, engine_error, entitlement_error, label, now};
use crate::Engine;
use crate::error::{EngineError, Result};

/// What the server says of the library, from [`Engine::sync_library_status`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncLibraryStatus {
    /// The server does not tell a library's status. A lapse shows only as a sync refused with
    /// [`SyncError::Lapsed`] or [`SyncError::LibraryLapsed`].
    NotOffered,
    Known(SyncStanding),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncStanding {
    /// Whether the server takes new changes: false once the subscription lapsed.
    pub entitled: bool,
    /// Bytes of files the server stores for the library, envelopes of rows not counted.
    pub used_bytes: u64,
    /// What `used_bytes` counts against; `None` when the server sets no allowance.
    pub allowance_bytes: Option<u64>,
}

/// A library's devices as its server lists them, with the names the library gave them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncDevices {
    /// In the order they were added, removed ones included; never the recovery key.
    pub devices: Vec<SyncDevice>,
    /// How many devices not removed the server allows; `None` when it does not say.
    pub max_devices: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncDevice {
    /// 32 hex digits, as [`Engine::rename_sync_device`] and [`Engine::remove_sync_device`] take.
    pub id: String,
    /// `None` when no device of the library named it yet.
    pub name: Option<String>,
    pub this_device: bool,
    /// The server refuses everything it asks; what it sent before stays in the library.
    pub removed: bool,
    /// The start of the hour, in unix seconds, of its last request the server served; for a
    /// removed device, its last request at all. `None` when the server does not say.
    pub last_seen: Option<u64>,
    pub proof: DeviceProof,
}

/// Whether the device showed, when it registered, that it held the library's secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceProof {
    Valid,
    /// No proof: an earlier version registered it, or the server keeps none. No reason to warn
    /// by itself, but it vouches for nothing.
    Absent,
    /// A proof that does not check: someone other than a device of the library may have added
    /// this key. Worth warning the reader about.
    Invalid,
}

/// What [`Engine::remove_sync_device`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncRemoval {
    /// Another device is removed; the list as the server answered it.
    Removed(SyncDevices),
    /// This device removed itself: the server refuses every sync from now on with
    /// [`SyncError::DeviceRemoved`].
    ThisDevice,
}

/// A name for this device when the reader gives none: the computer's name, or "This computer".
pub fn default_device_name() -> String {
    crate::plugin::this_computer()
        .map(|name| {
            let name = name.strip_suffix(".local").unwrap_or(&name);
            name.chars()
                .filter(|c| !c.is_control())
                .take(super::session::LABEL_MAX)
                .collect::<String>()
        })
        .and_then(|name| label(&name).ok())
        .unwrap_or_else(|| "This computer".to_owned())
}

fn device_id(id: &str) -> Result<DeviceId> {
    DeviceId::from_hex(id.trim()).ok_or_else(|| {
        EngineError::InvalidInput("a device id is 32 hex digits, as the device list shows".into())
    })
}

impl Engine {
    /// The identity of the library this one syncs with, to ask its server something.
    pub(crate) async fn syncing(&self) -> Result<Identity> {
        if !self.sync_installed().await? {
            return Err(SyncError::Off.into());
        }
        match self.identities().read().await? {
            Stored::Found(identity) => Ok(*identity),
            Stored::Newer => Err(SyncError::SchemaMismatch.into()),
            Stored::Missing | Stored::Unreadable => Err(SyncError::NeedsCredentials.into()),
        }
    }

    /// Writes this device's name from its identity unless the library already names it.
    pub(super) async fn name_this_device(&self, identity: &Identity) {
        let id = identity.credentials.device_id().to_hex();
        let named = async {
            let found: Option<i64> =
                sqlx::query_scalar("SELECT 1 FROM device_names WHERE device_id = ?")
                    .bind(&id)
                    .fetch_optional(self.storage.pool())
                    .await?;
            if found.is_none() {
                sqlx::query(
                    "INSERT INTO device_names (device_id, name) VALUES (?, ?) \
                     ON CONFLICT (device_id) DO NOTHING",
                )
                .bind(&id)
                .bind(&identity.device_label)
                .execute(self.storage.pool())
                .await?;
            }
            Ok::<_, sqlx::Error>(())
        };
        if let Err(error) = named.await {
            tracing::warn!(%error, "could not name this device; the next sync tries again");
        }
    }

    /// The library's status on its server. Changes nothing, so it may be asked freely.
    pub async fn sync_library_status(&self) -> Result<SyncLibraryStatus> {
        let identity = self.syncing().await?;
        let transport = HttpTransport::new(identity.origin.clone())?;
        self.sync_library_status_via(&identity, &transport).await
    }

    pub(crate) async fn sync_library_status_via<T: Transport>(
        &self,
        identity: &Identity,
        transport: &T,
    ) -> Result<SyncLibraryStatus> {
        match fongo_sync_client::library_status(transport, &identity.credentials, now).await {
            Ok(status) => Ok(SyncLibraryStatus::Known(standing(status))),
            Err(ClientError::NotOffered(Feature::LibraryStatus)) => {
                Ok(SyncLibraryStatus::NotOffered)
            }
            Err(e) => Err(engine_error(e)),
        }
    }

    /// Presents `entitlement`, a token the server's operator issued for this library, as when the
    /// reader renews a lapsed subscription, and answers the library's standing after it. The
    /// token is sent with this request alone and never stored or logged. A token older than the
    /// one the server holds changes nothing: compare `entitled`. After a lost answer, ask
    /// [`Engine::sync_library_status`] rather than present a token again.
    /// [`SyncError::EntitlementRefused`] when the server could not confirm it;
    /// [`SyncError::NotOffered`] when the server takes renewals only from its operator.
    pub async fn present_sync_entitlement(&self, entitlement: &str) -> Result<SyncStanding> {
        let identity = self.syncing().await?;
        let transport = HttpTransport::new(identity.origin.clone())?;
        self.present_sync_entitlement_via(&identity, entitlement, &transport)
            .await
    }

    pub(crate) async fn present_sync_entitlement_via<T: Transport>(
        &self,
        identity: &Identity,
        entitlement: &str,
        transport: &T,
    ) -> Result<SyncStanding> {
        let status = fongo_sync_client::present_entitlement(
            transport,
            &identity.credentials,
            entitlement,
            now,
        )
        .await
        .map_err(entitlement_error)?;
        if status.entitled {
            let lapse = |e: &SyncError| matches!(e, SyncError::Lapsed | SyncError::LibraryLapsed);
            self.clear_problem(lapse);
            self.resume_automatic_sync(lapse);
        }
        Ok(standing(status))
    }

    /// The library's devices as its server lists them, each with its name.
    pub async fn sync_devices(&self) -> Result<SyncDevices> {
        let identity = self.syncing().await?;
        let transport = HttpTransport::new(identity.origin.clone())?;
        self.sync_devices_via(&identity, &transport).await
    }

    pub(crate) async fn sync_devices_via<T: Transport>(
        &self,
        identity: &Identity,
        transport: &T,
    ) -> Result<SyncDevices> {
        let list = fongo_sync_client::list_devices(transport, &identity.credentials, now)
            .await
            .map_err(engine_error)?;
        self.named(list).await
    }

    async fn named(&self, list: DeviceList) -> Result<SyncDevices> {
        let names: HashMap<String, String> =
            sqlx::query_as::<_, (String, String)>("SELECT device_id, name FROM device_names")
                .fetch_all(self.storage.pool())
                .await?
                .into_iter()
                .collect();
        let devices = list
            .devices
            .into_iter()
            .map(|d| {
                let id = d.id.to_hex();
                SyncDevice {
                    name: names.get(&id).cloned(),
                    id,
                    this_device: d.this_device,
                    removed: d.removed,
                    last_seen: d.last_seen,
                    proof: match d.member {
                        MemberCheck::Valid => DeviceProof::Valid,
                        MemberCheck::Absent => DeviceProof::Absent,
                        MemberCheck::Invalid => DeviceProof::Invalid,
                    },
                }
            })
            .collect();
        Ok(SyncDevices {
            devices,
            max_devices: list.max_devices,
        })
    }

    /// Names the device `device` (its id from [`Engine::sync_devices`]) `name` on every device
    /// of the library, from the next sync. Needs no server.
    pub async fn rename_sync_device(&self, device: &str, name: &str) -> Result<()> {
        let id = device_id(device)?.to_hex();
        let name = label(name)?;
        if !self.sync_installed().await? {
            return Err(SyncError::Off.into());
        }
        sqlx::query(
            "INSERT INTO device_names (device_id, name) VALUES (?, ?) \
             ON CONFLICT (device_id) DO UPDATE SET name = excluded.name \
             WHERE name IS NOT excluded.name",
        )
        .bind(id)
        .bind(name)
        .execute(self.storage.pool())
        .await?;
        Ok(())
    }

    /// Removes `device` (its id from [`Engine::sync_devices`]) from the library on its server,
    /// which from then on refuses everything that device asks. Its name stays, since the list
    /// goes on showing it. Removal rests on the server alone: the removed device still holds the
    /// library's secret.
    ///
    /// What the removed device had not sent arrives only if it rejoins with the recovery code.
    /// Removing the last device not removed is allowed; only the recovery code then adds a device
    /// again. This device may name itself: [`SyncRemoval::ThisDevice`], and its later syncs are
    /// refused with [`SyncError::DeviceRemoved`] until it rejoins or leaves. Safe to repeat.
    ///
    /// [`EngineError::NotFound`] for an id the library does not list; [`SyncError::ServerFault`]
    /// when the server answers a removal of a device it lists with a list that lacks it, since
    /// that device may still have access; [`SyncError::NotOffered`] when the server cannot
    /// remove devices.
    pub async fn remove_sync_device(&self, device: &str) -> Result<SyncRemoval> {
        let identity = self.syncing().await?;
        let transport = HttpTransport::new(identity.origin.clone())?;
        self.remove_sync_device_via(&identity, device, &transport)
            .await
    }

    pub(crate) async fn remove_sync_device_via<T: Transport>(
        &self,
        identity: &Identity,
        device: &str,
        transport: &T,
    ) -> Result<SyncRemoval> {
        let device = device_id(device)?;
        let credentials = &identity.credentials;
        if device != credentials.device_id() {
            let listed = fongo_sync_client::list_devices(transport, credentials, now)
                .await
                .map_err(engine_error)?;
            if !listed.devices.iter().any(|d| d.id == device) {
                return Err(EngineError::NotFound(format!(
                    "no device {} in this library",
                    device.to_hex()
                )));
            }
        }
        let removal = fongo_sync_client::remove_device(transport, credentials, device, now)
            .await
            .map_err(engine_error)?;
        match removal {
            Removal::Removed(list) => Ok(SyncRemoval::Removed(self.named(list).await?)),
            Removal::ThisDevice => {
                self.set_problem(SyncError::DeviceRemoved);
                self.stop_automatic_sync(&SyncError::DeviceRemoved);
                Ok(SyncRemoval::ThisDevice)
            }
            Removal::NotListed(_) => Err(SyncError::ServerFault(
                "the server answered the removal of a device it lists without that device; \
                 nothing was removed, and the device may still have access"
                    .into(),
            )
            .into()),
            other => Err(EngineError::Other(format!(
                "sync: removal answered {other:?}"
            ))),
        }
    }

    /// Brings this device back into the library after it was removed, keeping its identity, so
    /// the next [`Engine::sync_now`] sends what was written here meanwhile. It asks for the
    /// library's recovery code, as joining does. That is no lock: removal is enforced by the
    /// server alone, and a removed device can still show its recovery code and so rejoin. Needs
    /// a free place among the library's devices ([`SyncError::DeviceLimit`]). On a device that
    /// was never removed it changes nothing.
    pub async fn rejoin_sync_library(&self, recovery_code: &str) -> Result<()> {
        let identity = self.syncing().await?;
        let transport = HttpTransport::new(identity.origin.clone())?;
        self.rejoin_sync_library_via(recovery_code, &transport)
            .await
    }

    pub(crate) async fn rejoin_sync_library_via<T: Transport>(
        &self,
        recovery_code: &str,
        transport: &T,
    ) -> Result<()> {
        let _held = self.sync.held.lock().await;
        let _lock = self.sync_lock()?;
        let mut identity = self.syncing().await?;
        let given = Credentials::for_recovery_code(recovery_code).map_err(engine_error)?;
        if given.recovery_code() != identity.credentials.recovery_code() {
            return Err(EngineError::InvalidInput(
                "that is the recovery code of another library".into(),
            ));
        }
        let registered =
            fongo_sync_client::join_library_with(transport, &identity.credentials, now).await;
        let registration = match registered {
            Ok(fongo_sync_client::Registered {
                wrap: fongo_sync_client::WrapListing::Kept,
                proof_kept: true,
                ..
            }) => Registration::Member,
            Ok(_) | Err(ClientError::RegisteredOtherwise { .. }) => Registration::NotMember,
            Err(e) => return Err(engine_error(e)),
        };
        if registration != identity.registration {
            identity.registration = registration;
            self.identities().write(&identity).await?;
        }
        self.clear_problem(|e| matches!(e, SyncError::DeviceRemoved | SyncError::NotAMember));
        self.resume_automatic_sync(|e| {
            matches!(e, SyncError::DeviceRemoved | SyncError::NotAMember)
        });
        Ok(())
    }
}

fn standing(status: fongo_sync_client::protocol::api::LibraryStatus) -> SyncStanding {
    SyncStanding {
        entitled: status.entitled,
        used_bytes: status.used_bytes,
        allowance_bytes: status.allowance_bytes,
    }
}
