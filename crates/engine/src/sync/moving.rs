//! Moving this library to a synced library made anew, as when the server deleted the one it
//! synced with. The change capture and every row's id stay, and everything here is sent to the
//! new library, so the devices that move each keep one copy of every row; leaving and joining
//! again would give every row a new id on each device, and so a copy from each.
//!
//! One device makes the new library ([`Engine::remake_sync_library`]), the others follow it with
//! its recovery code ([`Engine::follow_sync_library`]). Each registers its new credentials with
//! the server, kept in a file of their own beside the identity ([`NEXT_FILE_NAME`]) and syncing
//! nothing; then, in one transaction, the kernel moves the database to the new library, and once
//! that commits, the new credentials replace the identity. Until the move commits, the identity
//! names the library moved from, so nothing syncs with the new one: a sync of the new library
//! before the move would send only what was never sent, and the rows the old library took would
//! never reach it. A stop after the move and before the switch leaves the old library refused by
//! the kernel ([`ClientError::MovedAway`]); the next sync finds that and finishes the switch.

use fongo_sync_client::protocol::LibraryId;
use fongo_sync_client::protocol::api::ErrorCode;
use fongo_sync_client::{Credentials, Error as ClientError, Registered, Standing, Transport};
use fongo_sync_sqlite::Replica;
use zeroize::Zeroizing;

use super::http::{HttpTransport, Origin};
use super::identity::{
    Hosted, Identities, Identity, NEXT_FILE_NAME, Purpose, Registration, Stored,
};
use super::replica;
use super::session::{
    Held, LEAVE_WAIT, RecoveryCode, SyncConnection, SyncError, db_error, engine_error,
    entitlement_error, label, now,
};
use crate::Engine;
use crate::error::{EngineError, Result};
use crate::storage::begin;

/// Where a move stops, as a process that stops there would.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MoveStop {
    /// The new library registered, before the move.
    Registered,
    /// Inside the move's transaction, which rolls back.
    InsideMove,
    /// The move committed, before the switch to the new credentials.
    Moved,
}

/// Beside the next identity: the library and device of the credentials a create went out with.
const CREATE_SENT_FILE_NAME: &str = "sync-identity-next-created";

fn sent_mark(library: LibraryId, device: fongo_sync_client::protocol::DeviceId) -> String {
    format!("{} {}", library.to_hex(), device.to_hex())
}

/// What a move joins: a library it makes, with the entitlement token a server that requires one
/// takes, or one another device made.
pub(super) enum Joining<'a> {
    Made { entitlement: Option<&'a str> },
    Following(&'a str),
}

/// A move as its caller asked for it.
pub(super) struct MoveAsked<'a> {
    pub(super) origin: Origin,
    pub(super) device_label: &'a str,
    /// The library the caller saw this one sync with, as hex: a move from another is refused.
    pub(super) seen: &'a str,
    pub(super) joining: Joining<'a>,
}

/// Registers the credentials of the library a move goes to: joins one another device made, or
/// creates one, with `entitlement` where it is given.
async fn register<T: Transport>(
    transport: &T,
    identity: &Identity,
    entitlement: Option<&str>,
) -> std::result::Result<Registered, ClientError> {
    let credentials = &identity.credentials;
    match (identity.purpose, entitlement) {
        (Purpose::Join, _) => {
            fongo_sync_client::join_library_with(transport, credentials, now).await
        }
        (_, Some(token)) => {
            fongo_sync_client::create_library_with_entitlement(transport, credentials, token, now)
                .await
        }
        (_, None) => fongo_sync_client::create_library_with(transport, credentials, now).await,
    }
}

impl Engine {
    /// Makes a new synced library on the server at `server_url` from this one, which syncs with
    /// a library its server deleted or that its devices leave for another, and moves this
    /// library to it; returns the new library's recovery code. Unlike leaving and creating, it
    /// keeps every row's identity: each other device that follows the new library with
    /// [`Engine::follow_sync_library`] keeps one copy of each row, where joining it would double
    /// every row without a natural identity. Everything here is sent to the new library by the
    /// next sync, including what the old library never took, and so is everything each device
    /// that follows holds.
    ///
    /// `library` is the library the caller saw this one sync with ([`crate::SyncState`]): when it
    /// syncs with another by the time the move begins, as when another process or app moved it
    /// meanwhile, nothing is done and the answer is [`SyncError::LibraryChanged`]. `entitlement`
    /// is the token for a server that requires one to create a library, as
    /// [`Engine::create_sync_library_with_entitlement`] takes; without one such a server refuses
    /// with [`SyncError::EntitlementNeeded`] before anything is registered. A hosted library is
    /// made anew through its site instead ([`Engine::start_hosted_remake`]): a link's tokens are
    /// for the library it was made for.
    ///
    /// The new credentials are stored before the server is asked, and the move is made only once
    /// it registered them, so a call whose answer was lost is repeated by calling again: it
    /// makes the same library and registers nothing twice. Until the move commits nothing syncs
    /// with the new library; a stop after it is finished by the next sync. [`SyncError::Off`]
    /// when this library does not sync.
    pub async fn remake_sync_library(
        &self,
        server_url: &str,
        device_label: &str,
        library: &str,
        entitlement: Option<&str>,
    ) -> Result<RecoveryCode> {
        let origin = Origin::parse(server_url)?;
        let transport = HttpTransport::new(origin.clone())?;
        self.remake_sync_library_via(origin, device_label, library, entitlement, &transport)
            .await
    }

    pub(crate) async fn remake_sync_library_via<T: Transport>(
        &self,
        origin: Origin,
        device_label: &str,
        library: &str,
        entitlement: Option<&str>,
        transport: &T,
    ) -> Result<RecoveryCode> {
        let asked = MoveAsked {
            origin,
            device_label,
            seen: library,
            joining: Joining::Made { entitlement },
        };
        let _link = self.sync.link.lock().await;
        Box::pin(self.move_via(asked, transport)).await
    }

    /// Moves this library to the synced library `recovery_code` names, on the server at
    /// `server_url`, which another device made with [`Engine::remake_sync_library`] from the
    /// library both synced with: every row keeps its identity, so the two keep one copy of each.
    /// Everything here is sent to the new library by the next sync, including what the old
    /// library never took. `library` is as [`Engine::remake_sync_library`] takes it;
    /// [`SyncError::AlreadyOn`] when this library already syncs with the one the code names.
    /// A link to a hosted site is for the library it was made for: after the move the link
    /// status says [`crate::HostedLinkStage::Unfinished`], and [`Engine::start_hosted_link`]
    /// links this device to the new library.
    pub async fn follow_sync_library(
        &self,
        server_url: &str,
        recovery_code: &str,
        device_label: &str,
        library: &str,
    ) -> Result<()> {
        let origin = Origin::parse(server_url)?;
        let transport = HttpTransport::new(origin.clone())?;
        self.follow_sync_library_via(origin, recovery_code, device_label, library, &transport)
            .await
    }

    pub(crate) async fn follow_sync_library_via<T: Transport>(
        &self,
        origin: Origin,
        recovery_code: &str,
        device_label: &str,
        library: &str,
        transport: &T,
    ) -> Result<()> {
        let asked = MoveAsked {
            origin,
            device_label,
            seen: library,
            joining: Joining::Following(recovery_code),
        };
        let _link = self.sync.link.lock().await;
        Box::pin(self.move_via(asked, transport)).await.map(|_| ())
    }

    /// The identity of the library a move goes to, stored before the move commits.
    pub(super) fn next_identities(&self) -> Identities {
        let mut next = self.identities();
        next.path = self.data_dir().join(NEXT_FILE_NAME);
        next
    }

    /// Whether a create went out with the stored next credentials, as the mark written before it
    /// says: the library may exist, so they are not dropped for another move. Reads no secret.
    pub(super) fn next_create_sent(&self) -> Result<bool> {
        let Stored::Found(header) = self.next_identities().peek()? else {
            return Ok(false);
        };
        match std::fs::read_to_string(self.data_dir().join(CREATE_SENT_FILE_NAME)) {
            Ok(mark) => Ok(mark.trim_end() == sent_mark(header.library, header.device)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// Marks, durably and before the create, that one goes out with `identity`'s credentials.
    fn mark_create_sent(&self, identity: &Identity) -> Result<()> {
        use std::io::Write;
        let dir = self.data_dir();
        let mark = sent_mark(
            identity.credentials.library_id(),
            identity.credentials.device_id(),
        );
        let mut file = tempfile::Builder::new()
            .prefix(".sync-identity-next-created.")
            .tempfile_in(dir)?;
        writeln!(file, "{mark}")?;
        file.as_file().sync_all()?;
        file.persist(dir.join(CREATE_SENT_FILE_NAME))
            .map_err(|e| e.error)?;
        #[cfg(unix)]
        std::fs::File::open(dir)?.sync_all()?;
        Ok(())
    }

    pub(super) fn forget_create_sent(&self) -> Result<()> {
        match std::fs::remove_file(self.data_dir().join(CREATE_SENT_FILE_NAME)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    /// Drops the stored next credentials with their keychain item, then the mark of a create,
    /// and tries again to remove keychain items left over.
    pub(super) async fn drop_next(&self) -> Result<()> {
        self.next_identities().remove().await?;
        self.forget_create_sent()?;
        self.remove_keychain_left().await;
        Ok(())
    }

    /// The move itself, under the held and files locks and the sync lock; the caller holds the
    /// link's lock.
    pub(super) async fn move_via<T: Transport>(
        &self,
        asked: MoveAsked<'_>,
        transport: &T,
    ) -> Result<RecoveryCode> {
        self.refuse_in_memory()?;
        let MoveAsked {
            origin,
            device_label,
            seen,
            joining,
        } = asked;
        let device_label = label(device_label)?;
        let mut held = self.sync.held.lock().await;
        let _files = self.sync.files.lock().await;
        let _lock = self.sync_lock_within(LEAVE_WAIT).await?;
        if !self.sync_installed().await? {
            return Err(SyncError::Off.into());
        }
        let current = match self.identities().read().await? {
            Stored::Found(identity) => identity,
            Stored::Newer => return Err(SyncError::SchemaMismatch.into()),
            Stored::Missing | Stored::Unreadable => {
                return Err(SyncError::NeedsCredentials.into());
            }
        };
        let from = current.credentials.library_id();
        let seen = LibraryId::from_hex(seen).ok_or_else(|| {
            EngineError::InvalidInput("a library id is 32 hexadecimal digits".into())
        })?;
        if seen != from {
            return Err(SyncError::LibraryChanged.into());
        }
        let next = self.next_identities();
        let stored = match next.read().await? {
            Stored::Found(stored) if stored.origin == origin => Some(stored),
            Stored::Newer => return Err(SyncError::SchemaMismatch.into()),
            _ => None,
        };
        // A link's tokens are for the library it was made for: the new one carries the site and
        // server without a grant, which says to link this device again.
        let carried = super::hosted::linked(&current)
            .filter(|h| h.server == origin)
            .map(|h| Hosted { grant: None, ..h });
        let (reused, fresh, purpose, entitlement) = match joining {
            Joining::Made { entitlement } => (
                stored.filter(|s| s.purpose == Purpose::Create),
                None,
                Purpose::Create,
                entitlement,
            ),
            Joining::Following(code) => {
                let fresh = Credentials::for_recovery_code(code).map_err(engine_error)?;
                let reused = stored.filter(|s| {
                    s.purpose == Purpose::Join
                        && s.credentials.recovery_code() == fresh.recovery_code()
                });
                (reused, Some(fresh), Purpose::Join, None)
            }
        };
        let granted = reused
            .as_ref()
            .and_then(|r| r.hosted.clone())
            .filter(|h| h.grant.is_some());
        if purpose == Purpose::Create
            && entitlement.is_none()
            && granted.is_none()
            && carried.is_some()
        {
            // A hosted server takes a token for the library it creates, which only its site
            // gives: nothing is stored or asked.
            return Err(SyncError::EntitlementNeeded.into());
        }
        let stored_already = reused.is_some();
        let credentials = match (reused, fresh) {
            (Some(reused), _) => reused.credentials,
            (None, Some(fresh)) => fresh,
            (None, None) => Credentials::for_new_library().map_err(engine_error)?,
        };
        let to = credentials.library_id();
        if to == from {
            return Err(SyncError::AlreadyOn.into());
        }
        let code = RecoveryCode(Zeroizing::new(credentials.recovery_code()));
        let max = fongo_sync_client::max_envelope(transport)
            .await
            .map_err(engine_error)?;
        let mut identity = Identity {
            origin,
            device_label,
            credentials,
            purpose,
            registration: Registration::Pending,
            hosted: granted.or(carried),
            format: 0,
        };
        if !stored_already {
            // Credentials a create went out with stay while the library it made may exist.
            if self.next_create_sent()? {
                return Err(SyncError::RemakeUnfinished.into());
            }
            self.drop_next().await?;
        }
        next.write(&identity).await?;
        let marking = purpose == Purpose::Create && !self.next_create_sent()?;
        if purpose == Purpose::Create {
            self.mark_create_sent(&identity)?;
        }
        let registered = register(transport, &identity, entitlement).await;
        // Only the mark this attempt set comes off: an earlier create with these credentials may
        // have reached the server.
        if marking && matches!(&registered, Err(ClientError::Transport(e)) if e.is_unsent()) {
            self.forget_create_sent()?;
        }
        identity.registration = self
            .registration_in(registered, entitlement, transport, &identity.credentials)
            .await?;
        next.write(&identity).await?;
        #[cfg(test)]
        if held.stop_move == Some(MoveStop::Registered) {
            return Err(SyncError::Interrupted.into());
        }
        self.move_replica(&mut held, from, to, max).await?;
        #[cfg(test)]
        if held.stop_move == Some(MoveStop::Moved) {
            return Err(SyncError::Interrupted.into());
        }
        self.switch_to_next(&identity).await?;
        Ok(code)
    }

    /// The kernel's move of this database from `from` to `to`. Where the database moved from
    /// `from` to another library already, whose credentials did not reach this device (a move
    /// that stopped before its switch and lost them), it moves on from that one, so everything
    /// goes to `to`.
    async fn move_replica(
        &self,
        held: &mut Held,
        from: LibraryId,
        to: LibraryId,
        max: Option<u64>,
    ) -> Result<()> {
        let replica = replica()?.with_max_envelope(max);
        match self.move_once(held, &replica, from, to).await? {
            Some(left_for) => match self.move_once(held, &replica, left_for, to).await? {
                None => Ok(()),
                Some(_) => Err(SyncError::MoveUnfinished.into()),
            },
            None => Ok(()),
        }
    }

    /// One move in a transaction of its own; the library the database left `from` for, with
    /// nothing changed, where it left it for another than `to`.
    async fn move_once(
        &self,
        held: &mut Held,
        replica: &Replica,
        from: LibraryId,
        to: LibraryId,
    ) -> Result<Option<LibraryId>> {
        let mut conn = SyncConnection::open(self, held).await?;
        let moved = async {
            let mut tx = begin::write_on(conn.get()).await.map_err(db_error)?;
            match fongo_sync_client::move_to_library(&mut tx, replica, from, to).await {
                Ok(_) => {}
                Err(ClientError::MovedAway { to: left_for }) => return Ok(Some(left_for)),
                Err(e) => return Err(engine_error(e)),
            }
            #[cfg(test)]
            if held.stop_move == Some(MoveStop::InsideMove) {
                return Err(SyncError::Interrupted.into());
            }
            tx.commit().await.map_err(db_error)?;
            Ok(None)
        }
        .await;
        conn.close().await;
        moved
    }

    /// Makes the stored identity of the library moved to this device's identity, once the move
    /// committed, and starts its schedule afresh.
    async fn switch_to_next(&self, identity: &Identity) -> Result<()> {
        self.identities().switch_to(&self.next_identities()).await?;
        self.forget_create_sent()?;
        self.schedule_anew();
        self.clear_problem(|_| true);
        self.name_this_device(identity).await;
        Ok(())
    }

    /// Finishes a move that committed and stopped before the switch, which the kernel says by
    /// refusing the library moved from: the stored identity of `to` becomes this device's. One
    /// that names another library, was never registered, or cannot be read is never taken up:
    /// [`SyncError::MoveUnfinished`], and nothing changes. A keychain that cannot be asked is
    /// [`SyncError::KeychainUnavailable`], as anywhere.
    pub(super) async fn finish_move(&self, to: LibraryId) -> Result<()> {
        let identity = match self.next_identities().read().await? {
            Stored::Found(identity)
                if identity.credentials.library_id() == to
                    && identity.registration != Registration::Pending =>
            {
                identity
            }
            _ => return Err(SyncError::MoveUnfinished.into()),
        };
        self.switch_to_next(&identity).await
    }

    /// What a registration's answer says of the device, as [`Engine::registration`] does. The
    /// stored next credentials go where the server will never take them: the device was
    /// removed, the library is gone or deleted, or its devices do not list this one. The next
    /// move then makes new ones. A lapsed library keeps them, since it may be the one a create
    /// whose answer was lost made, and renewing restores it. A refusal for want of an
    /// entitlement reads as create reads it.
    async fn registration_in<T: Transport>(
        &self,
        answer: std::result::Result<Registered, ClientError>,
        entitlement: Option<&str>,
        transport: &T,
        credentials: &Credentials,
    ) -> Result<Registration> {
        let (answer, unlisted) = match answer {
            Err(e) if e.standing() == Some(Standing::NotEntitled) => {
                return Err(match entitlement {
                    Some(_) => entitlement_error(e),
                    None => SyncError::EntitlementNeeded.into(),
                });
            }
            // A create answers `library_exists` both where the library's devices do not list
            // this one and where they could not be read: the list tells the two apart. Only a
            // list in the documented form that lacks this device drops the credentials; one that
            // is not is an error, which keeps them.
            Err(
                refused @ ClientError::Server {
                    code: ErrorCode::LibraryExists,
                    ..
                },
            ) => match fongo_sync_client::list_devices(transport, credentials, now).await {
                Err(ClientError::NotListed { .. }) => (Err(refused), true),
                Err(read @ ClientError::MalformedResponse(_)) => (Err(read), false),
                Err(
                    read @ ClientError::Server {
                        code:
                            ErrorCode::DeviceRemoved
                            | ErrorCode::UnknownDevice
                            | ErrorCode::LibraryNotFound
                            | ErrorCode::LibraryDeleted
                            | ErrorCode::LibraryLapsed,
                        ..
                    },
                ) => (Err(read), false),
                _ => (Err(refused), false),
            },
            answer => (answer, false),
        };
        if let Err(ClientError::Server { code, .. }) = &answer {
            match code {
                ErrorCode::DeviceRemoved => {
                    self.drop_next().await?;
                    return Err(SyncError::RemovedBeforeRegistering.into());
                }
                ErrorCode::LibraryNotFound
                | ErrorCode::LibraryDeleted
                | ErrorCode::UnknownDevice => {
                    self.drop_next().await?;
                }
                _ if unlisted => self.drop_next().await?,
                _ => {}
            }
        }
        self.registration(answer).await
    }
}
