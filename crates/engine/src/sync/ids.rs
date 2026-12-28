//! The sync ids a local row is known by, for permanent references: what a device that heard of
//! the row from sync can have named it by.
//!
//! The kernel answers neither question in full, so both stand in for a per-row lookup it does
//! not offer. [`Replica::gid_of`] gives a removed row's id for a new row that took its local id
//! until the next collect, so [`gid_of`] reads `gone` of the kernel's private `fongo_dirty`, as
//! `collect` does for a minted key. Nothing lists the ids of one group, so [`gids_of`] reads the
//! private `fongo_alias` and `fongo_shadow` for ids that may share the row's group and asks
//! [`Replica::group_of`] of each. Check both again at every move of the kernel pin.
//!
//! [`Replica::gid_of`]: fongo_sync_sqlite::Replica::gid_of
//! [`Replica::group_of`]: fongo_sync_sqlite::Replica::group_of

use fongo_sync_sqlite::Replica;
use fongo_sync_sqlite::core::Gid;
use sqlx::SqliteConnection;

use super::{installed, kernel, replica};
use crate::error::Result;

/// The id sync knows the row by, its group's where it is one with others; `None` without sync,
/// before sync has collected the row, and for a row that took a removed row's local id since.
pub(crate) async fn gid_of(
    conn: &mut SqliteConnection,
    collection: &str,
    local_id: i64,
) -> Result<Option<Gid>> {
    if !installed(&mut *conn).await? {
        return Ok(None);
    }
    gid_of_with(conn, &replica()?, collection, local_id).await
}

/// [`gid_of`] through `replica`, in a library that syncs.
pub(crate) async fn gid_of_with(
    conn: &mut SqliteConnection,
    replica: &Replica,
    collection: &str,
    local_id: i64,
) -> Result<Option<Gid>> {
    let Some(gid) = replica
        .gid_of(&mut *conn, collection, local_id)
        .await
        .map_err(kernel)?
    else {
        return Ok(None);
    };
    Ok((!took_a_removed_id(conn, collection, local_id).await?).then_some(gid))
}

/// Whether the row with minted key `local_id` was written on the local id of a row removed since
/// the last collect: a new entity to the next collect, whatever id the kernel still gives it.
pub(crate) async fn took_a_removed_id(
    conn: &mut SqliteConnection,
    collection: &str,
    local_id: i64,
) -> Result<bool> {
    let remade: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM fongo_dirty WHERE collection = ? AND key = ? AND gone > 0",
    )
    .bind(collection)
    .bind(format!("[{local_id}]"))
    .fetch_optional(&mut *conn)
    .await?;
    Ok(remade.is_some())
}

/// Every id the row's entity is held under, [`gid_of`]'s first; none where it has none.
pub(crate) async fn gids_of(
    conn: &mut SqliteConnection,
    collection: &str,
    local_id: i64,
) -> Result<Vec<Gid>> {
    let Some(gid) = gid_of(&mut *conn, collection, local_id).await? else {
        return Ok(Vec::new());
    };
    let replica = replica()?;
    let identities = replica
        .registry()
        .collections()
        .iter()
        .find(|c| c.name == collection)
        .map(|c| c.identity.clone())
        .unwrap_or_default();
    let mut found = vec![gid];
    let mut next = 0;
    while next < found.len() && found.len() < MAX_GROUP {
        let at = found[next];
        next += 1;
        for near in alike(&mut *conn, collection, &identities, at).await? {
            if !found.contains(&near) {
                found.push(near);
            }
        }
    }
    let mut gids = vec![gid];
    for candidate in found.into_iter().skip(1) {
        let (group, _) = replica
            .group_of(&mut *conn, collection, candidate)
            .await
            .map_err(kernel)?;
        if group == gid {
            gids.push(candidate);
        }
    }
    Ok(gids)
}

/// Ids looked at for one group; a group past it is named by those found.
const MAX_GROUP: usize = 64;

/// Ids sync may hold to be one with `gid`: those declared the same as it, and those with its
/// values for every field of one of the collection's identities. The kernel's own answer,
/// `Replica::group_of`, then decides which are.
async fn alike(
    conn: &mut SqliteConnection,
    collection: &str,
    identities: &[Vec<String>],
    gid: Gid,
) -> Result<Vec<Gid>> {
    let mut near: Vec<Vec<u8>> = sqlx::query_scalar(
        "SELECT b FROM fongo_alias WHERE collection = ?1 AND a = ?2
         UNION SELECT a FROM fongo_alias WHERE collection = ?1 AND b = ?2",
    )
    .bind(collection)
    .bind(&gid.0[..])
    .fetch_all(&mut *conn)
    .await?;
    for fields in identities {
        near.extend(sharing_all(conn, collection, fields, gid).await?);
    }
    Ok(near
        .into_iter()
        .filter_map(|g| <[u8; 16]>::try_from(g.as_slice()).ok().map(Gid))
        .collect())
}

/// The other entities of `collection` that hold `gid`'s values for every one of `fields`. The
/// rest are tested against each entity the first matches, so the first is the field the fewest
/// entities share, as far as a bounded count tells.
async fn sharing_all(
    conn: &mut SqliteConnection,
    collection: &str,
    fields: &[String],
    gid: Gid,
) -> Result<Vec<Vec<u8>>> {
    // The one entity's entries outermost, found by entity, each then looked up by value.
    const SAME: &str = "FROM fongo_shadow s INDEXED BY fongo_shadow_entity
         CROSS JOIN fongo_shadow o INDEXED BY fongo_shadow_value
           ON o.collection = s.collection AND o.field = s.field
          AND o.value IS s.value AND o.is_ref = s.is_ref
        WHERE s.collection = ?1 AND s.gid = ?2 AND s.field = ?3 AND o.gid <> s.gid";
    let mut counted = Vec::new();
    for field in fields {
        let n: i64 =
            sqlx::query_scalar(&format!("SELECT count(*) FROM (SELECT 1 {SAME} LIMIT 256)"))
                .bind(collection)
                .bind(&gid.0[..])
                .bind(field)
                .fetch_one(&mut *conn)
                .await?;
        counted.push((n, field));
    }
    counted.sort();
    let Some(((_, first), rest)) = counted.split_first() else {
        return Ok(Vec::new());
    };
    let mut sql = format!("SELECT DISTINCT o.gid {SAME}");
    for i in 0..rest.len() {
        sql.push_str(&format!(
            " AND EXISTS (SELECT 1 FROM fongo_shadow s{i} INDEXED BY fongo_shadow_entity
                 CROSS JOIN fongo_shadow o{i}
                 INDEXED BY fongo_shadow_entity
                    ON o{i}.collection = s{i}.collection AND o{i}.gid = o.gid AND o{i}.field = s{i}.field
                 WHERE s{i}.collection = ?1 AND s{i}.gid = ?2 AND s{i}.field = ?{}
                   AND o{i}.value IS s{i}.value AND o{i}.is_ref = s{i}.is_ref)",
            i + 4
        ));
    }
    let mut query = sqlx::query_scalar(&sql)
        .bind(collection)
        .bind(&gid.0[..])
        .bind(*first);
    for (_, field) in rest {
        query = query.bind(*field);
    }
    Ok(query.fetch_all(&mut *conn).await?)
}
