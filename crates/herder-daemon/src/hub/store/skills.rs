//! The hub's skill library (`docs/specs/hub-skills.md`): a row per skill, with its files as
//! JSON, whether it is enabled on every machine, and when it last changed.

use herder_protocol::{HubSkill, SkillFile, Timestamp};
use herder_store::SqlTime;
use rusqlite::{OptionalExtension, params};

use super::{HubStore, Result};

impl HubStore {
    /// Every skill, ordered by name.
    pub fn skills(&self) -> Result<Vec<HubSkill>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT name, files, enabled, updated_at FROM skills ORDER BY name")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, bool>(2)?,
                row.get::<_, SqlTime>(3)?.0,
            ))
        })?;
        let mut skills = Vec::new();
        for row in rows {
            let (name, files, enabled, updated_at) = row?;
            skills.push(HubSkill {
                name,
                enabled,
                files: serde_json::from_str(&files)?,
                updated_at,
            });
        }
        Ok(skills)
    }

    /// Whether the library has skill `name`.
    pub fn has_skill(&self, name: &str) -> Result<bool> {
        Ok(self
            .conn
            .prepare_cached("SELECT 1 FROM skills WHERE name = ?1")?
            .query_row([name], |_| Ok(()))
            .optional()?
            .is_some())
    }

    /// Adds skill `name` with exactly `files`, enabled, or replaces the files of the one of
    /// that name, keeping whether it is enabled.
    pub fn put_skill(&mut self, name: &str, files: &[SkillFile], at: Timestamp) -> Result<()> {
        self.conn
            .prepare_cached(
                "INSERT INTO skills (name, files, enabled, updated_at) VALUES (?1, ?2, 1, ?3)
                 ON CONFLICT (name) DO UPDATE SET files = ?2, updated_at = ?3",
            )?
            .execute(params![name, serde_json::to_string(files)?, SqlTime(at)])?;
        Ok(())
    }

    /// Adds skill `name` with `files`, enabled as `enabled`, unless the library has one of that
    /// name; whether it was added.
    pub fn add_skill(
        &mut self,
        name: &str,
        files: &[SkillFile],
        enabled: bool,
        at: Timestamp,
    ) -> Result<bool> {
        let added = self
            .conn
            .prepare_cached(
                "INSERT OR IGNORE INTO skills (name, files, enabled, updated_at)
                 VALUES (?1, ?2, ?3, ?4)",
            )?
            .execute(params![
                name,
                serde_json::to_string(files)?,
                enabled,
                SqlTime(at)
            ])?;
        Ok(added == 1)
    }

    /// Removes skill `name`; false when there is none.
    pub fn delete_skill(&mut self, name: &str) -> Result<bool> {
        let deleted = self
            .conn
            .prepare_cached("DELETE FROM skills WHERE name = ?1")?
            .execute([name])?;
        Ok(deleted == 1)
    }

    /// Enables or disables skill `name` on every machine; false when there is none.
    pub fn set_skill_enabled(&mut self, name: &str, enabled: bool, at: Timestamp) -> Result<bool> {
        let set = self
            .conn
            .prepare_cached("UPDATE skills SET enabled = ?2, updated_at = ?3 WHERE name = ?1")?
            .execute(params![name, enabled, SqlTime(at)])?;
        Ok(set == 1)
    }
}

#[cfg(test)]
mod tests {
    use herder_protocol::Bytes;

    use super::*;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn files(text: &str) -> Vec<SkillFile> {
        vec![
            SkillFile {
                path: "SKILL.md".into(),
                data: Bytes(text.as_bytes().to_vec()),
                executable: false,
            },
            SkillFile {
                path: "scripts/run.sh".into(),
                data: Bytes(vec![0, 159, 146, 150]),
                executable: true,
            },
        ]
    }

    #[test]
    fn the_skills_table_reads_back_what_was_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        let mut store = HubStore::open(&path).unwrap();
        assert!(store.skills().unwrap().is_empty());
        store
            .put_skill("review", &files("v1"), at("2027-01-15T08:00:00Z"))
            .unwrap();
        assert!(
            store
                .add_skill("grilling", &files("g"), false, at("2027-01-15T08:01:00Z"))
                .unwrap()
        );
        // An upload of a name the library has leaves the hub's copy.
        assert!(
            !store
                .add_skill(
                    "review",
                    &files("theirs"),
                    false,
                    at("2027-01-15T08:02:00Z")
                )
                .unwrap()
        );
        drop(store);

        // Reopened, the table holds every file byte for byte.
        let mut store = HubStore::open(&path).unwrap();
        assert_eq!(
            store.skills().unwrap(),
            [
                HubSkill {
                    name: "grilling".into(),
                    enabled: false,
                    files: files("g"),
                    updated_at: at("2027-01-15T08:01:00Z"),
                },
                HubSkill {
                    name: "review".into(),
                    enabled: true,
                    files: files("v1"),
                    updated_at: at("2027-01-15T08:00:00Z"),
                },
            ]
        );
        assert!(store.has_skill("review").unwrap());

        // A put keeps whether the skill is enabled.
        assert!(
            store
                .set_skill_enabled("review", false, at("2027-01-15T09:00:00Z"))
                .unwrap()
        );
        store
            .put_skill("review", &files("v2"), at("2027-01-15T10:00:00Z"))
            .unwrap();
        let review = store.skills().unwrap().remove(1);
        assert_eq!((review.enabled, review.files), (false, files("v2")));
        assert_eq!(review.updated_at, at("2027-01-15T10:00:00Z"));

        assert!(store.delete_skill("review").unwrap());
        assert!(!store.delete_skill("review").unwrap());
        assert!(
            !store
                .set_skill_enabled("review", true, at("2027-01-15T11:00:00Z"))
                .unwrap()
        );
        assert!(!store.has_skill("review").unwrap());
        assert_eq!(store.skills().unwrap().len(), 1);
    }
}
