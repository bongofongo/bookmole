//! The stable error taxonomy: [`ApiError`] is a code plus a message, and the code is the promise.
//! `EngineError` is neither serializable nor a contract, so it never crosses the seam.

use serde::{Deserialize, Serialize};

use bookmole::{EngineError, ErrorClass, FileKept, SyncError};

/// What went wrong, coarsely. Codes are appended, never renamed; an unknown code reads as
/// `Internal`.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    NotFound,
    InvalidInput,
    InvalidIsbn,
    /// A review's rating has no entry in the Goodreads lookup table; the fix is a mapping, no rounding.
    UnmappedRating,
    /// Calibre, or the half this feature needs, is not installed. Not a failure: show the feature as
    /// unavailable.
    CalibreMissing,
    CalibreFailed,
    Provider,
    Timeout,
    /// A provider refused us for quota reasons; the one class with its own UI text.
    RateLimited,
    Network,
    Io,
    Parse,
    Decode,
    Database,
    /// The platform has no filesystem-notification service to offer.
    Watch,
    /// bookmole declined to write to a mounted reader. A decision, not a fault: show the reader's
    /// state and the next move.
    PluginRefused,
    WirelessRefused,
    /// The request itself was malformed — bad JSON, or a method this build does
    /// not have. Produced by the transport, never by the engine.
    BadRequest,
    /// Sync is off for this library: `CreateSyncLibrary` or `JoinSyncLibrary` turns it on.
    SyncOff,
    /// This library already syncs: `LeaveSyncLibrary` first to create or join another.
    SyncAlreadyOn,
    /// The library syncs, but this device's sync identity is missing from the data directory.
    /// `LeaveSyncLibrary`, then `JoinSyncLibrary` with the recovery code, puts it right.
    SyncNeedsCredentials,
    /// What was given is not a recovery code; most likely mistyped.
    SyncCodeInvalid,
    /// The sync server could not be reached. Check the address and the connection, or try later.
    SyncUnreachable,
    /// The sync server does not accept this device or code for this library: it does not know
    /// the library, or no longer lists the device.
    SyncRefused,
    /// The sync server's limit on devices, storage or service for this library was reached.
    SyncLimitReached,
    /// This device's clock is too far from the sync server's; set it right and try again.
    SyncClockSkew,
    /// The server or the library was synced by a newer version: this one needs an update.
    SyncNeedsUpdate,
    /// Another writer held the library and sync gave way, it was stopped part-way, the server
    /// asked this device to wait (over one of its limits on requests for a while), or another
    /// Bookmole on this data directory is syncing; what was done is kept, and trying again later
    /// carries on.
    SyncBusy,
    /// The library needs an update and sync could not be paused for it, so it did not open.
    /// Closing the library's other windows and trying again may let it.
    SyncCannotPause,
    /// The address answers, but not as a sync server should.
    SyncServerFault,
    /// The sync server's copy of the library changed in a way this device cannot follow: it was
    /// restored from a backup or lost changes. Nothing on this device is lost, but this version
    /// has no repair, and every sync fails so; `SyncStatus` keeps saying so across restarts. The
    /// only way to sync again is to leave and join again with the recovery code on each device
    /// that says so, which duplicates on every device the books without an ISBN, with their
    /// highlights, every copy and reading, and the lists with their entries.
    SyncServerLogChanged,
    /// One change written here is larger than the sync server accepts, so nothing written here
    /// since can be sent; what other devices send still arrives. The message names the table
    /// and field.
    SyncChangeTooLarge,
    /// The book store's folder cannot be written now (missing, perhaps a drive not mounted;
    /// read-only; not a folder). Nothing was written; `StoreLocation` says which.
    StoreUnavailable,
    /// The folder is not this library's book store yet: its marker is missing or another's, or
    /// it holds other files. `SetStoreLocation` with `adopt` takes it; nothing was written.
    StoreNeedsAdopting,
    /// This device was removed from the synced library. Nothing here is lost: `RejoinSyncLibrary`
    /// with the recovery code brings it back and the next sync sends what waited, or
    /// `LeaveSyncLibrary` stops syncing here.
    SyncDeviceRemoved,
    /// The sync server does not list this device in the library: it lost the record, or the
    /// library under this id is another. `RejoinSyncLibrary` with the recovery code adds it again.
    SyncNotAMember,
    /// The sync server holds no such library: the address is wrong, or the server deleted its
    /// copy without saying so (`sync_library_deleted` where it does). Nothing here is lost.
    SyncNoSuchLibrary,
    /// The library's subscription lapsed: the server is read-only for it. What other devices sent
    /// still arrives; edits here wait and are sent once it is renewed (`PresentSyncEntitlement`).
    SyncLapsed,
    /// The server could not confirm the entitlement given: missing, expired, for another library
    /// or not one it can verify. Get a fresh one and try again; nothing was registered twice.
    SyncEntitlementRefused,
    /// The library reached the server's storage limit. Nothing is lost.
    SyncLibraryFull,
    /// The library's stored files are over its allowance. Nothing is lost.
    SyncOverAllowance,
    /// The server lists as many devices in the library as it allows: removing one
    /// (`RemoveSyncDevice`) may free a place.
    SyncDeviceLimit,
    /// The sync server does not offer this: it cannot remove devices, or does not tell a
    /// library's status nor take a renewal from a device.
    SyncNotOffered,
    /// This sync server creates a library only with an entitlement, and none was given:
    /// `CreateSyncLibraryWithEntitlement` with one from its service.
    SyncEntitlementNeeded,
    /// The server lists this device as removed, so the create or join did not register it.
    /// Nothing here is lost, and making the same request again registers it as a new device.
    SyncRemovedBeforeRegistering,
    /// This device's sync secret is in the system keychain, which could not be read (locked, or
    /// access refused): unlock it and try again. Nothing was changed.
    SyncKeychainUnavailable,
    /// A server's or site's address is plain `http://` to a host that is neither this computer
    /// nor on a private network: use `https://`.
    SyncNeedsHttps,
    /// This device holds no link to a hosted subscription, or no link was started to finish:
    /// `StartHostedLink`.
    HostedNotLinked,
    /// The site no longer accepts this device's link (revoked, or the library unlinked on the
    /// account page): `StartHostedLink` links it again.
    HostedLinkRevoked,
    /// The site no longer knows the link being confirmed: `StartHostedLink` again.
    HostedLinkLost,
    /// The site asked for fewer requests: try again after the seconds the message names.
    HostedSiteBusy,
    /// The site could not be reached, or cannot link devices or issue tokens just now: try
    /// again later.
    HostedSiteUnavailable,
    /// The site refused a request this version made: the app may need an update.
    HostedSiteRefused,
    /// A link is under way on this device (a code waiting, or a confirmed link to finish):
    /// `PollHostedLink` carries it on, or `AbandonHostedLink` drops it before a new start.
    HostedLinkUnderWay,
    /// Which site hosts that sync server is not known: name `site` in `StartHostedLink`.
    HostedSiteNeeded,
    /// The book is in Recently deleted, and this is a write only a reader who sees the book would
    /// make; `RestoreBook` allows it. Answered by `UpdateProgress`, `Reread`, `PutDown`, `PickUp`,
    /// `FinishReadingOn`, `OpenReflection`, `OpenReview`, `OpenReflectionRecord`,
    /// `CreateHighlight`, `SetCardPassage`, `MergeReadings`, `AddCopy`, `UpdateCopy`, `DeleteCopy`,
    /// `KeepCopyHere`, `MergeCopies`, `EnsureUnrecordedCopy` and the other requests that write a
    /// copy or place one, `CreateFlashcard`, `AddToList`, `MoveInList`, `RemoveFromList`, and
    /// `CreateNote` for a new note about the book. Older builds answered these with
    /// `invalid_input`.
    InRecentlyDeleted,
    /// The book is in the library, not in Recently deleted, and `RemoveForGood` removes only a
    /// book there: it was never removed, or it was brought back, here or on another device,
    /// before the removal. Nothing was changed.
    InLibrary,
    /// `RemoveFileOfNoBook` or `RemoveLeftBookFile`: the bytes at the file's place are not the
    /// recorded ones, so it is left as it is. Older builds answered `invalid_input`.
    FileNotTheRecordedBytes,
    /// `RemoveFileOfNoBook` or `RemoveLeftBookFile`: a book records the file, or one with the
    /// same bytes or place, again, so it is left as it is. Older builds answered `invalid_input`.
    FileOfABook,
    /// `RemoveFileOfNoBook`: this device does not hold the file. Older builds answered
    /// `invalid_input`.
    FileNotHere,
    /// `RemoveFileOfNoBook` or `RemoveLeftBookFile`: nothing is at the file's place any more.
    /// Older builds answered `invalid_input`.
    FileGone,
    /// A save from a stated base (`UpdateNoteBodyFrom`, `UpdateNotePartFrom`,
    /// `SetAnnotationFrom`) found the value changed since that base was read, most likely by a
    /// sync. Nothing was written; `detail` holds what is stored now, to show beside what was
    /// typed. Saving again from it succeeds.
    ///
    /// The note requests that take no base (`UpdateNoteBody`, `UpdateNotePart`, `ContinueNote`,
    /// `LinkMention`) answer it while another device's text is stored and not in the note's file
    /// yet, or when the file changes as they write it. A sync usually writes the file, after which
    /// they succeed; until then `UpdateNoteBodyFrom` with the base in `detail` does.
    ChangedSinceRead,
    /// The sync server deleted its copy of the library, as a hosted service may after a
    /// subscription lapsed. Everything on this device is kept; automatic sync stops. Older builds
    /// answered `sync_no_such_library`.
    ///
    /// To sync again, one device makes the library anew (`RemakeSyncLibrary`) and the others
    /// follow it with its recovery code (`FollowSyncLibrary`). Every row keeps its identity, so
    /// nothing is doubled, and each device sends what the old library never took. Leaving and
    /// joining instead doubles every row without a natural identity: books without an ISBN with
    /// their highlights, and every copy, reading and list.
    SyncLibraryDeleted,
    /// The library's subscription lapsed past the read-only stage of `sync_lapsed`: the sync
    /// server serves nothing of it until it is renewed (`PresentSyncEntitlement`), and keeps its
    /// copy meanwhile. Nothing here is lost; edits here wait and are sent once it is renewed.
    /// Older builds answered `sync_lapsed`.
    SyncLibraryLapsed,
    /// This library moved to another synced library (`RemakeSyncLibrary`, `FollowSyncLibrary`),
    /// and the move stopped before this device took up the new library's credentials, which are
    /// missing, unreadable, or name another library. `FollowSyncLibrary` with the new library's
    /// recovery code finishes the move; nothing syncs until then, and nothing is lost.
    SyncMoveUnfinished,
    /// `RemakeSyncLibrary` or `FollowSyncLibrary` named a library this one no longer syncs with:
    /// another app or process moved, joined or left it meanwhile. Nothing was done; show
    /// `SyncStatus` again before offering the move.
    SyncLibraryChanged,
    /// `RemakeSyncLibrary`, `FollowSyncLibrary` or `StartHostedRemake` would drop the only
    /// credentials of a library this device made anew, whose create went out and whose answer was
    /// lost or whose move was not made. `RemakeSyncLibrary` (or `StartHostedRemake`) again
    /// finishes it; `LeaveSyncLibrary` drops it.
    SyncRemakeUnfinished,
    /// `SetNoteKind`, `CreateNote` or `OpenLiteratureNote`: the note cannot take that kind. A
    /// reflection or review needs a reading and a literature note an item, and that reading or
    /// item already has its one note of the kind; the message names that note. Nothing changed.
    /// Older builds answered `invalid_input` or `database`.
    NoteKindRefused,
    /// `Query`: the query cannot be read (a field no scope has, a field of another scope, a value
    /// of the wrong shape, a range that ends before it starts, unbalanced parentheses or quotes),
    /// cannot be answered yet, or the request around it is wrong (sort, cursor, limit, today,
    /// offset). `detail` is `query`: what is wrong and where.
    InvalidQuery,
    /// `EventsAfter`, `WaitForEvents`: the events after the cursor are no longer all kept (the
    /// log keeps 30 days, and the newest 1,000 longer), or the cursor is another library's.
    /// `detail` is `event_cursor`, naming the oldest cursor kept; read from it, or from
    /// `EventCursorNow` to skip what was missed.
    CursorExpired,
    /// Anything else, and anything a client's build is too old to name.
    #[serde(other)]
    Internal,
}

#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiError {
    pub code: ErrorCode,
    /// The engine's own `Display`, already scrubbed of API keys.
    pub message: String,
    /// What the error carries beyond its message, for the codes that say they carry it; `null`
    /// otherwise, or from a build that does not say.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional = nullable))]
    pub detail: Option<ApiErrorDetail>,
}

/// What an error carries beyond its message: for `changed_since_read`, the value stored now, and
/// for `invalid_query`, what is wrong with the query. The reader's own text is in both, so show
/// it, never log it.
#[cfg_attr(
    feature = "ts",
    derive(ts_rs::TS),
    ts(export, export_to = "bindings.ts")
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "now", rename_all = "snake_case")]
pub enum ApiErrorDetail {
    /// A note's body as stored now, and its base: save from this base to replace it.
    NoteBody { body: String, base: String },
    /// A highlight's annotation as stored now (`null` for none): give it as `was` to replace it.
    Annotation { annotation: Option<String> },
    /// `invalid_query`: why the query was refused, and where in its text.
    Query { error: Box<crate::QueryErrorDto> },
    /// `cursor_expired`: the oldest cursor the event log reads from.
    EventCursor { oldest: String },
    /// A detail this build does not know.
    #[serde(other)]
    Unknown,
}

impl ApiError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        ApiError {
            code,
            message: message.into(),
            detail: None,
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        ApiError::new(ErrorCode::BadRequest, message)
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ApiError {}

impl From<EngineError> for ApiError {
    fn from(e: EngineError) -> Self {
        let detail = match &e {
            EngineError::ChangedSinceRead { now, .. } => Some(match now.as_ref() {
                bookmole::StoredNow::NoteBody(b) => ApiErrorDetail::NoteBody {
                    body: b.body.clone(),
                    base: b.base.clone(),
                },
                bookmole::StoredNow::Annotation(a) => ApiErrorDetail::Annotation {
                    annotation: a.clone(),
                },
            }),
            EngineError::Query(q) => Some(ApiErrorDetail::Query {
                error: Box::new(q.clone().into()),
            }),
            EngineError::CursorExpired { oldest } => Some(ApiErrorDetail::EventCursor {
                oldest: oldest.clone(),
            }),
            _ => None,
        };
        ApiError {
            code: code_for(&e),
            message: e.to_string(),
            detail,
        }
    }
}

fn code_for(e: &EngineError) -> ErrorCode {
    match e {
        EngineError::NotFound(_) => ErrorCode::NotFound,
        EngineError::InvalidInput(_) | EngineError::TiedThroughHidden(_) => ErrorCode::InvalidInput,
        EngineError::InRecentlyDeleted { .. } => ErrorCode::InRecentlyDeleted,
        EngineError::InLibrary { .. } => ErrorCode::InLibrary,
        EngineError::FileKept { reason, .. } => match reason {
            FileKept::NotTheRecordedBytes => ErrorCode::FileNotTheRecordedBytes,
            FileKept::OfABook => ErrorCode::FileOfABook,
            FileKept::NotHere => ErrorCode::FileNotHere,
            FileKept::Gone => ErrorCode::FileGone,
        },
        EngineError::InvalidIsbn(_) => ErrorCode::InvalidIsbn,
        EngineError::UnmappedRating { .. } => ErrorCode::UnmappedRating,
        EngineError::CalibreMissing { .. } => ErrorCode::CalibreMissing,
        EngineError::Calibre { .. } => ErrorCode::CalibreFailed,
        EngineError::Db(_) | EngineError::Migrate(_) => ErrorCode::Database,
        EngineError::Io(_) => ErrorCode::Io,
        EngineError::Epub(_) | EngineError::Pdf(_) | EngineError::Sidecar(_) => ErrorCode::Parse,
        EngineError::Watch(_) => ErrorCode::Watch,
        EngineError::PluginRefused(_) => ErrorCode::PluginRefused,
        EngineError::WirelessRefused(_) => ErrorCode::WirelessRefused,
        EngineError::Timeout { .. } => ErrorCode::Timeout,
        EngineError::Provider { .. } | EngineError::Http(_) => match ErrorClass::from(e) {
            ErrorClass::RateLimited => ErrorCode::RateLimited,
            ErrorClass::Timeout => ErrorCode::Timeout,
            ErrorClass::Decode => ErrorCode::Decode,
            ErrorClass::Network => ErrorCode::Network,
            _ => ErrorCode::Provider,
        },
        EngineError::Json(_) => ErrorCode::Decode,
        EngineError::Url(_) | EngineError::Format(_) | EngineError::Other(_) => ErrorCode::Internal,
        EngineError::Sync(e) => sync_code(e),
        EngineError::StoreUnavailable { .. } => ErrorCode::StoreUnavailable,
        EngineError::StoreNeedsAdopting { .. } => ErrorCode::StoreNeedsAdopting,
        EngineError::ChangedSinceRead { .. } => ErrorCode::ChangedSinceRead,
        EngineError::NoteKindRefused(bookmole::KindRefusal::Unknown(_)) => ErrorCode::InvalidInput,
        EngineError::NoteKindRefused(_) => ErrorCode::NoteKindRefused,
        EngineError::Query(_) => ErrorCode::InvalidQuery,
        EngineError::CursorExpired { .. } => ErrorCode::CursorExpired,
        EngineError::EventLog(_) => ErrorCode::Database,
    }
}

fn sync_code(e: &SyncError) -> ErrorCode {
    match e {
        SyncError::Off => ErrorCode::SyncOff,
        SyncError::AlreadyOn => ErrorCode::SyncAlreadyOn,
        SyncError::NeedsCredentials => ErrorCode::SyncNeedsCredentials,
        SyncError::CodeInvalid => ErrorCode::SyncCodeInvalid,
        SyncError::Unreachable => ErrorCode::SyncUnreachable,
        SyncError::Refused { code, .. } => match code.as_str() {
            "unauthenticated" | "bad_signature" | "forbidden" | "invalid_proof" => {
                ErrorCode::SyncRefused
            }
            "device_removed" => ErrorCode::SyncDeviceRemoved,
            "unknown_device" => ErrorCode::SyncNotAMember,
            "library_not_found" => ErrorCode::SyncNoSuchLibrary,
            "library_deleted" => ErrorCode::SyncLibraryDeleted,
            "not_entitled" => ErrorCode::SyncLapsed,
            "library_lapsed" => ErrorCode::SyncLibraryLapsed,
            "library_full" => ErrorCode::SyncLibraryFull,
            "quota_exceeded" => ErrorCode::SyncOverAllowance,
            "device_limit" => ErrorCode::SyncDeviceLimit,
            "stale_request" => ErrorCode::SyncClockSkew,
            "replayed_request" | "rate_limited" => ErrorCode::SyncBusy,
            "internal" | "unknown" | "not_found" | "method_not_allowed" | "too_large" => {
                ErrorCode::SyncServerFault
            }
            _ => ErrorCode::Internal,
        },
        SyncError::ServerFault(_) => ErrorCode::SyncServerFault,
        SyncError::ClockSkew => ErrorCode::SyncClockSkew,
        SyncError::SchemaMismatch => ErrorCode::SyncNeedsUpdate,
        SyncError::Interrupted | SyncError::Busy => ErrorCode::SyncBusy,
        SyncError::CannotPause(_) => ErrorCode::SyncCannotPause,
        SyncError::ServerLogChanged { .. } => ErrorCode::SyncServerLogChanged,
        SyncError::ChangeTooLarge { .. } => ErrorCode::SyncChangeTooLarge,
        SyncError::DeviceRemoved => ErrorCode::SyncDeviceRemoved,
        SyncError::NotAMember => ErrorCode::SyncNotAMember,
        SyncError::NoSuchLibrary => ErrorCode::SyncNoSuchLibrary,
        SyncError::LibraryDeleted => ErrorCode::SyncLibraryDeleted,
        SyncError::Lapsed => ErrorCode::SyncLapsed,
        SyncError::LibraryLapsed => ErrorCode::SyncLibraryLapsed,
        SyncError::EntitlementRefused => ErrorCode::SyncEntitlementRefused,
        SyncError::LibraryFull => ErrorCode::SyncLibraryFull,
        SyncError::OverAllowance => ErrorCode::SyncOverAllowance,
        SyncError::DeviceLimit => ErrorCode::SyncDeviceLimit,
        SyncError::NotOffered(_) => ErrorCode::SyncNotOffered,
        SyncError::EntitlementNeeded => ErrorCode::SyncEntitlementNeeded,
        SyncError::RemovedBeforeRegistering => ErrorCode::SyncRemovedBeforeRegistering,
        SyncError::KeychainUnavailable => ErrorCode::SyncKeychainUnavailable,
        SyncError::NeedsHttps => ErrorCode::SyncNeedsHttps,
        SyncError::NotLinked => ErrorCode::HostedNotLinked,
        SyncError::LinkRevoked => ErrorCode::HostedLinkRevoked,
        SyncError::LinkLost => ErrorCode::HostedLinkLost,
        SyncError::SiteBusy { .. } => ErrorCode::HostedSiteBusy,
        SyncError::SiteUnavailable => ErrorCode::HostedSiteUnavailable,
        SyncError::SiteRefused { .. } => ErrorCode::HostedSiteRefused,
        SyncError::LinkUnderWay => ErrorCode::HostedLinkUnderWay,
        SyncError::SiteNeeded => ErrorCode::HostedSiteNeeded,
        SyncError::MoveUnfinished => ErrorCode::SyncMoveUnfinished,
        SyncError::LibraryChanged => ErrorCode::SyncLibraryChanged,
        SyncError::RemakeUnfinished => ErrorCode::SyncRemakeUnfinished,
        _ => ErrorCode::Internal,
    }
}

pub type ApiResult<T> = std::result::Result<T, ApiError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_variants_a_caller_branches_on_get_their_own_code() {
        assert_eq!(
            ApiError::from(EngineError::NotFound("book id 3".into())).code,
            ErrorCode::NotFound
        );
        assert_eq!(
            ApiError::from(EngineError::CalibreMissing {
                tool: "calibredb".into()
            })
            .code,
            ErrorCode::CalibreMissing
        );
        assert_eq!(
            ApiError::from(EngineError::UnmappedRating {
                value: 4.5,
                scale: "default".into()
            })
            .code,
            ErrorCode::UnmappedRating
        );
    }

    /// A refusal to remove a file says why in its code, and in the engine's own words.
    #[test]
    fn each_reason_a_file_is_kept_has_its_own_code() {
        let cases = [
            (FileKept::NotTheRecordedBytes, "file_not_the_recorded_bytes"),
            (FileKept::OfABook, "file_of_a_book"),
            (FileKept::NotHere, "file_not_here"),
            (FileKept::Gone, "file_gone"),
        ];
        for (reason, wire) in cases {
            let api = ApiError::from(EngineError::FileKept {
                reason,
                message: "Middlemarch.epub is left as it is".into(),
            });
            assert_eq!(serde_json::to_value(api.code).unwrap(), wire, "{reason:?}");
            assert_eq!(api.message, "Middlemarch.epub is left as it is");
        }
        let api = ApiError::from(EngineError::InLibrary { book_id: 3 });
        assert_eq!(serde_json::to_value(api.code).unwrap(), "in_library");
    }

    #[test]
    fn the_message_is_the_engines_own_display() {
        let e = EngineError::InvalidIsbn("978-oops".into());
        let want = e.to_string();
        assert_eq!(ApiError::from(e).message, want);
    }

    #[test]
    fn rate_limiting_survives_the_translation() {
        let e = EngineError::Provider {
            provider: bookmole::ProviderId::GoogleBooks,
            message: "HTTP 429 rate limit".into(),
        };
        assert_eq!(ApiError::from(e).code, ErrorCode::RateLimited);
    }

    #[test]
    fn an_unknown_code_degrades_instead_of_failing_to_parse() {
        let raw = r#"{"code":"invented_in_a_later_version","message":"boom"}"#;
        let e: ApiError = serde_json::from_str(raw).unwrap();
        assert_eq!(e.code, ErrorCode::Internal);
        assert_eq!(e.message, "boom");
    }

    #[test]
    fn a_key_never_survives_into_an_api_error() {
        // Pins that translating an error does not undo the provider's key scrubbing.
        let e = EngineError::Provider {
            provider: bookmole::ProviderId::GoogleBooks,
            message: bookmole::providers::googlebooks::scrub_key(
                "https://www.googleapis.com/books/v1/volumes?q=x&key=SUPERSECRET failed",
            ),
        };
        assert!(!ApiError::from(e).message.contains("SUPERSECRET"));
    }

    #[test]
    #[expect(clippy::too_many_lines)]
    fn each_sync_failure_a_reader_can_act_on_has_its_own_code() {
        let refused = |code: &str| SyncError::Refused {
            status: 400,
            code: code.into(),
        };
        let cases = [
            (SyncError::Off, ErrorCode::SyncOff, "sync_off"),
            (
                SyncError::AlreadyOn,
                ErrorCode::SyncAlreadyOn,
                "sync_already_on",
            ),
            (
                SyncError::NeedsCredentials,
                ErrorCode::SyncNeedsCredentials,
                "sync_needs_credentials",
            ),
            (
                SyncError::CodeInvalid,
                ErrorCode::SyncCodeInvalid,
                "sync_code_invalid",
            ),
            (
                SyncError::Unreachable,
                ErrorCode::SyncUnreachable,
                "sync_unreachable",
            ),
            (
                refused("unknown_device"),
                ErrorCode::SyncNotAMember,
                "sync_not_a_member",
            ),
            (
                refused("library_not_found"),
                ErrorCode::SyncNoSuchLibrary,
                "sync_no_such_library",
            ),
            (
                refused("bad_signature"),
                ErrorCode::SyncRefused,
                "sync_refused",
            ),
            (
                refused("device_limit"),
                ErrorCode::SyncDeviceLimit,
                "sync_device_limit",
            ),
            (
                refused("library_full"),
                ErrorCode::SyncLibraryFull,
                "sync_library_full",
            ),
            (
                refused("not_entitled"),
                ErrorCode::SyncLapsed,
                "sync_lapsed",
            ),
            (
                refused("library_lapsed"),
                ErrorCode::SyncLibraryLapsed,
                "sync_library_lapsed",
            ),
            (
                refused("library_deleted"),
                ErrorCode::SyncLibraryDeleted,
                "sync_library_deleted",
            ),
            (
                refused("stale_request"),
                ErrorCode::SyncClockSkew,
                "sync_clock_skew",
            ),
            (
                refused("internal"),
                ErrorCode::SyncServerFault,
                "sync_server_fault",
            ),
            (
                refused("not_found"),
                ErrorCode::SyncServerFault,
                "sync_server_fault",
            ),
            (
                refused("malformed_request"),
                ErrorCode::Internal,
                "internal",
            ),
            (
                refused("replayed_request"),
                ErrorCode::SyncBusy,
                "sync_busy",
            ),
            (
                refused("too_large"),
                ErrorCode::SyncServerFault,
                "sync_server_fault",
            ),
            (
                SyncError::ServerFault("the server's response is malformed".into()),
                ErrorCode::SyncServerFault,
                "sync_server_fault",
            ),
            (
                SyncError::ClockSkew,
                ErrorCode::SyncClockSkew,
                "sync_clock_skew",
            ),
            (
                SyncError::SchemaMismatch,
                ErrorCode::SyncNeedsUpdate,
                "sync_needs_update",
            ),
            (SyncError::Interrupted, ErrorCode::SyncBusy, "sync_busy"),
            (SyncError::Busy, ErrorCode::SyncBusy, "sync_busy"),
            (
                SyncError::CannotPause("the database is locked".into()),
                ErrorCode::SyncCannotPause,
                "sync_cannot_pause",
            ),
        ];
        for (error, code, wire) in cases {
            let message = error.to_string();
            let api = ApiError::from(EngineError::Sync(error));
            assert_eq!(api.code, code, "{message}");
            assert_eq!(api.message, message);
            assert_eq!(serde_json::to_value(api.code).unwrap(), wire);
        }
    }

    /// What stops a device's syncing until it is put right, and a device the library removed.
    #[test]
    fn a_sync_stopped_for_good_says_why() {
        let cases = [
            (
                SyncError::Refused {
                    status: 401,
                    code: "device_removed".into(),
                },
                ErrorCode::SyncDeviceRemoved,
                "sync_device_removed",
            ),
            (
                SyncError::ServerLogChanged { at: 7 },
                ErrorCode::SyncServerLogChanged,
                "sync_server_log_changed",
            ),
            (
                SyncError::ChangeTooLarge {
                    row: bookmole::SyncRow {
                        collection: "note_bodies".into(),
                        key: Some("[3]".into()),
                    },
                    field: "body".into(),
                },
                ErrorCode::SyncChangeTooLarge,
                "sync_change_too_large",
            ),
        ];
        for (error, code, wire) in cases {
            let message = error.to_string();
            let api = ApiError::from(EngineError::Sync(error));
            assert_eq!(api.code, code, "{message}");
            assert_eq!(api.message, message);
            assert_eq!(serde_json::to_value(api.code).unwrap(), wire);
        }
    }

    /// Each refusal of a device's standing in its library has a code saying what to do.
    #[test]
    fn each_refusal_of_standing_has_its_own_code() {
        let cases = [
            (SyncError::DeviceRemoved, "sync_device_removed"),
            (SyncError::NotAMember, "sync_not_a_member"),
            (SyncError::NoSuchLibrary, "sync_no_such_library"),
            (SyncError::LibraryDeleted, "sync_library_deleted"),
            (SyncError::Lapsed, "sync_lapsed"),
            (SyncError::LibraryLapsed, "sync_library_lapsed"),
            (SyncError::EntitlementRefused, "sync_entitlement_refused"),
            (SyncError::EntitlementNeeded, "sync_entitlement_needed"),
            (
                SyncError::RemovedBeforeRegistering,
                "sync_removed_before_registering",
            ),
            (SyncError::LibraryFull, "sync_library_full"),
            (SyncError::OverAllowance, "sync_over_allowance"),
            (SyncError::DeviceLimit, "sync_device_limit"),
            (SyncError::MoveUnfinished, "sync_move_unfinished"),
            (SyncError::LibraryChanged, "sync_library_changed"),
            (SyncError::RemakeUnfinished, "sync_remake_unfinished"),
            (
                SyncError::NotOffered(bookmole::SyncFeature::DeviceRemoval),
                "sync_not_offered",
            ),
        ];
        for (error, wire) in cases {
            let api = ApiError::from(EngineError::Sync(error.clone()));
            assert_eq!(
                serde_json::to_value(api.code).unwrap(),
                serde_json::json!(wire),
                "{error:?}"
            );
        }
    }

    /// Every refusal the sync protocol defines is decided here; a code added to the kernel does
    /// not compile until it is.
    #[test]
    fn every_refusal_a_server_may_send_has_a_decided_code() {
        use bookmole::test_server::RefusalCode as R;

        for &refusal in R::ALL.iter().chain(&[R::Unknown]) {
            let want = match refusal {
                R::Unauthenticated | R::BadSignature | R::Forbidden | R::InvalidProof => {
                    ErrorCode::SyncRefused
                }
                R::DeviceRemoved => ErrorCode::SyncDeviceRemoved,
                R::UnknownDevice => ErrorCode::SyncNotAMember,
                R::LibraryNotFound => ErrorCode::SyncNoSuchLibrary,
                R::LibraryDeleted => ErrorCode::SyncLibraryDeleted,
                R::NotEntitled => ErrorCode::SyncLapsed,
                R::LibraryLapsed => ErrorCode::SyncLibraryLapsed,
                R::LibraryFull => ErrorCode::SyncLibraryFull,
                R::QuotaExceeded => ErrorCode::SyncOverAllowance,
                R::DeviceLimit => ErrorCode::SyncDeviceLimit,
                R::StaleRequest => ErrorCode::SyncClockSkew,
                R::ReplayedRequest | R::RateLimited => ErrorCode::SyncBusy,
                R::Internal | R::Unknown | R::NotFound | R::MethodNotAllowed | R::TooLarge => {
                    ErrorCode::SyncServerFault
                }
                R::MalformedRequest
                | R::MalformedEnvelope
                | R::LibraryExists
                | R::EnvelopeWrongLibrary
                | R::EnvelopeWrongDevice
                | R::EnvelopeBadSignature
                | R::BlobNotFound
                | R::BlobIncomplete
                | R::BlobMismatch
                | R::BlobTooLarge => ErrorCode::Internal,
            };
            let error = SyncError::Refused {
                status: refusal.status(),
                code: refusal.as_str().into(),
            };
            assert_eq!(
                ApiError::from(EngineError::Sync(error)).code,
                want,
                "{}",
                refusal.as_str()
            );
        }
    }
}
