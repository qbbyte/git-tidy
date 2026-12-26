use rusqlite::{params, Connection};
use serde::Serialize;

use crate::error::GitError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct List {
    pub id: i64,
    pub name: String,
    pub active: bool,
    pub files: Vec<String>,
}

fn clean_name(name: &str) -> Result<String, GitError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 60 {
        return Err(GitError::InvalidArgument {
            detail: "分组名不能为空，且最多 60 个字符".into(),
        });
    }
    Ok(name.to_string())
}

fn verify_list(conn: &Connection, repo_id: i64, id: i64) -> Result<(), GitError> {
    let exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM changelist WHERE id = ?1 AND repo_id = ?2)",
            params![id, repo_id],
            |row| row.get(0),
        )
        .map_err(crate::store::db::sqlite_failure)?;
    if !exists {
        return Err(GitError::InvalidArgument {
            detail: "分组不存在或不属于当前仓库".into(),
        });
    }
    Ok(())
}

fn in_tx(
    conn: &Connection,
    f: impl FnOnce(&Connection) -> Result<(), GitError>,
) -> Result<(), GitError> {
    conn.execute_batch("BEGIN;")
        .map_err(crate::store::db::sqlite_failure)?;
    match f(conn) {
        Ok(()) => conn
            .execute_batch("COMMIT;")
            .map_err(crate::store::db::sqlite_failure),
        Err(err) => {
            let _ = conn.execute_batch("ROLLBACK;");
            Err(err)
        }
    }
}

pub fn load(conn: &Connection, repo_id: i64) -> Result<Vec<List>, GitError> {
    let mut stmt = conn
        .prepare(
            "SELECT id, name, active FROM changelist WHERE repo_id = ?1
             ORDER BY active DESC, id ASC",
        )
        .map_err(crate::store::db::sqlite_failure)?;
    let mut lists = stmt
        .query_map(params![repo_id], |row| {
            Ok(List {
                id: row.get(0)?,
                name: row.get(1)?,
                active: row.get::<_, i64>(2)? != 0,
                files: Vec::new(),
            })
        })
        .map_err(crate::store::db::sqlite_failure)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(crate::store::db::sqlite_failure)?;

    let mut stmt = conn
        .prepare(
            "SELECT changelist_id, path FROM changelist_file WHERE repo_id = ?1
             ORDER BY path ASC",
        )
        .map_err(crate::store::db::sqlite_failure)?;
    let rows = stmt
        .query_map(params![repo_id], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(crate::store::db::sqlite_failure)?;
    for row in rows {
        let (id, path) = row.map_err(crate::store::db::sqlite_failure)?;
        if let Some(list) = lists.iter_mut().find(|item| item.id == id) {
            list.files.push(path);
        }
    }
    Ok(lists)
}

pub fn create(conn: &Connection, repo_id: i64, name: &str) -> Result<Vec<List>, GitError> {
    let name = clean_name(name)?;
    conn.execute(
        "INSERT INTO changelist (repo_id, name) VALUES (?1, ?2)",
        params![repo_id, name],
    )
    .map_err(|err| match err {
        rusqlite::Error::SqliteFailure(_, _) => GitError::InvalidArgument {
            detail: format!("已存在同名分组：{name}"),
        },
        other => crate::store::db::sqlite_failure(other),
    })?;
    load(conn, repo_id)
}

pub fn rename(conn: &Connection, repo_id: i64, id: i64, name: &str) -> Result<Vec<List>, GitError> {
    let name = clean_name(name)?;
    verify_list(conn, repo_id, id)?;
    conn.execute(
        "UPDATE changelist SET name = ?3 WHERE id = ?1 AND repo_id = ?2",
        params![id, repo_id, name],
    )
    .map_err(|err| match err {
        rusqlite::Error::SqliteFailure(_, _) => GitError::InvalidArgument {
            detail: format!("已存在同名分组：{name}"),
        },
        other => crate::store::db::sqlite_failure(other),
    })?;
    load(conn, repo_id)
}

pub fn delete(conn: &Connection, repo_id: i64, id: i64) -> Result<Vec<List>, GitError> {
    verify_list(conn, repo_id, id)?;
    in_tx(conn, |conn| {
        conn.execute(
            "DELETE FROM changelist_file WHERE repo_id = ?1 AND changelist_id = ?2",
            params![repo_id, id],
        )
        .map_err(crate::store::db::sqlite_failure)?;
        conn.execute(
            "DELETE FROM changelist WHERE repo_id = ?1 AND id = ?2",
            params![repo_id, id],
        )
        .map_err(crate::store::db::sqlite_failure)?;
        Ok(())
    })?;
    load(conn, repo_id)
}

pub fn assign(
    conn: &Connection,
    repo_id: i64,
    paths: &[String],
    list_id: Option<i64>,
) -> Result<Vec<List>, GitError> {
    if let Some(id) = list_id {
        verify_list(conn, repo_id, id)?;
    }
    in_tx(conn, |conn| {
        for path in paths {
            conn.execute(
                "DELETE FROM changelist_file WHERE repo_id = ?1 AND path = ?2",
                params![repo_id, path],
            )
            .map_err(crate::store::db::sqlite_failure)?;
            if let Some(id) = list_id {
                conn.execute(
                    "INSERT INTO changelist_file (repo_id, path, changelist_id) VALUES (?1, ?2, ?3)",
                    params![repo_id, path, id],
                )
                .map_err(crate::store::db::sqlite_failure)?;
            }
        }
        Ok(())
    })?;
    load(conn, repo_id)
}

pub fn set_active(conn: &Connection, repo_id: i64, id: i64) -> Result<Vec<List>, GitError> {
    verify_list(conn, repo_id, id)?;
    in_tx(conn, |conn| {
        conn.execute(
            "UPDATE changelist SET active = 0 WHERE repo_id = ?1",
            params![repo_id],
        )
        .map_err(crate::store::db::sqlite_failure)?;
        conn.execute(
            "UPDATE changelist SET active = 1 WHERE repo_id = ?1 AND id = ?2",
            params![repo_id, id],
        )
        .map_err(crate::store::db::sqlite_failure)?;
        Ok(())
    })?;
    load(conn, repo_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::db::Db;

    fn db() -> tempfile::TempDir {
        tempfile::tempdir().expect("tempdir")
    }

    fn id_of(lists: &[List], name: &str) -> i64 {
        lists.iter().find(|l| l.name == name).expect(name).id
    }

    #[test]
    fn create_rename_and_delete_lists() {
        let dir = db();
        let store = Db::open(dir.path()).expect("open");
        let conn = crate::store::db::lock(&store.conn);

        let lists = create(&conn, 1, "功能 A").expect("create");
        assert_eq!(lists.len(), 1);
        assert_eq!(lists[0].name, "功能 A");
        let id = lists[0].id;

        let lists = rename(&conn, 1, id, "功能 B").expect("rename");
        assert_eq!(lists[0].name, "功能 B");
        assert!(create(&conn, 1, "功能 B").is_err(), "同仓库不能重名");

        assert!(delete(&conn, 1, id).expect("delete").is_empty());
    }

    #[test]
    fn assign_moves_a_file_between_lists_and_out_of_them() {
        let dir = db();
        let store = Db::open(dir.path()).expect("open");
        let conn = crate::store::db::lock(&store.conn);

        let a = id_of(&create(&conn, 1, "A").expect("A"), "A");
        let b = id_of(&create(&conn, 1, "B").expect("B"), "B");
        let paths = vec!["src/a.rs".to_string(), "src/b.rs".to_string()];

        let lists = assign(&conn, 1, &paths, Some(a)).expect("assign a");
        assert_eq!(lists.iter().find(|l| l.id == a).unwrap().files, paths);

        let lists = assign(&conn, 1, &paths[..1], Some(b)).expect("assign b");
        assert_eq!(lists.iter().find(|l| l.id == a).unwrap().files, paths[1..]);
        assert_eq!(lists.iter().find(|l| l.id == b).unwrap().files, paths[..1]);

        let lists = assign(&conn, 1, &paths[..1], None).expect("unassign");
        assert_eq!(lists.iter().find(|l| l.id == a).unwrap().files, paths[1..]);
        assert!(lists.iter().find(|l| l.id == b).unwrap().files.is_empty());
    }

    #[test]
    fn lists_are_isolated_per_repo_and_active_is_unique() {
        let dir = db();
        let store = Db::open(dir.path()).expect("open");
        let conn = crate::store::db::lock(&store.conn);

        let a = id_of(&create(&conn, 1, "A").expect("A"), "A");
        let b = id_of(&create(&conn, 1, "B").expect("B"), "B");
        create(&conn, 2, "A").expect("other repo same name");

        let lists = set_active(&conn, 1, a).expect("active a");
        assert!(lists.iter().find(|l| l.id == a).unwrap().active);
        let lists = set_active(&conn, 1, b).expect("active b");
        assert!(!lists.iter().find(|l| l.id == a).unwrap().active);
        assert!(lists.iter().find(|l| l.id == b).unwrap().active);
        assert_eq!(load(&conn, 2).expect("repo 2").len(), 1);

        assert!(verify_list(&conn, 2, a).is_err(), "不能操作别的仓库的分组");
    }
}
