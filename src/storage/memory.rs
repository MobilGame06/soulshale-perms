//! An in-memory [`Storage`], used by the tests of other modules.
//!
//! It applies the same name rules and the same import validation as the JSON store, so code
//! that passes against it behaves the same on disk.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

use super::json::{check_name, validate_bundle};
use super::{Bundle, Storage, UserSummary};
use crate::error::PermsResult;
use crate::model::{Group, Track, User};

#[derive(Default)]
struct Data {
    groups: BTreeMap<String, Group>,
    tracks: BTreeMap<String, Track>,
    users: BTreeMap<u128, User>,
}

/// A store that keeps everything in memory and forgets it on drop.
#[derive(Default)]
pub struct MemoryStorage {
    data: Mutex<Data>,
}

impl MemoryStorage {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    fn data(&self) -> MutexGuard<'_, Data> {
        self.data.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Storage for MemoryStorage {
    fn load_groups(&self) -> PermsResult<Vec<Group>> {
        Ok(self.data().groups.values().cloned().collect())
    }

    fn save_group(&self, group: &Group) -> PermsResult<()> {
        check_name("group", &group.name)?;
        self.data().groups.insert(group.name.clone(), group.clone());
        Ok(())
    }

    fn delete_group(&self, name: &str) -> PermsResult<()> {
        check_name("group", name)?;
        self.data().groups.remove(name);
        Ok(())
    }

    fn load_tracks(&self) -> PermsResult<Vec<Track>> {
        Ok(self.data().tracks.values().cloned().collect())
    }

    fn save_track(&self, track: &Track) -> PermsResult<()> {
        check_name("track", &track.name)?;
        self.data().tracks.insert(track.name.clone(), track.clone());
        Ok(())
    }

    fn delete_track(&self, name: &str) -> PermsResult<()> {
        check_name("track", name)?;
        self.data().tracks.remove(name);
        Ok(())
    }

    fn load_user(&self, uuid: u128) -> PermsResult<Option<User>> {
        Ok(self.data().users.get(&uuid).cloned())
    }

    fn save_user(&self, user: &User) -> PermsResult<()> {
        self.data().users.insert(user.uuid, user.clone());
        Ok(())
    }

    fn delete_user(&self, uuid: u128) -> PermsResult<()> {
        self.data().users.remove(&uuid);
        Ok(())
    }

    fn list_users(&self) -> PermsResult<Vec<UserSummary>> {
        Ok(self
            .data()
            .users
            .values()
            .map(|u| UserSummary {
                uuid: u.uuid,
                name: u.name.clone(),
                primary_group: u.primary_group.clone(),
            })
            .collect())
    }

    fn export(&self) -> PermsResult<Bundle> {
        let data = self.data();
        Ok(Bundle {
            format: 1,
            groups: data.groups.values().cloned().collect(),
            tracks: data.tracks.values().cloned().collect(),
            users: data.users.values().cloned().collect(),
        })
    }

    fn import(&self, bundle: &Bundle) -> PermsResult<()> {
        validate_bundle(bundle)?;
        let mut data = self.data();
        data.groups = bundle
            .groups
            .iter()
            .map(|g| (g.name.clone(), g.clone()))
            .collect();
        data.tracks = bundle
            .tracks
            .iter()
            .map(|t| (t.name.clone(), t.clone()))
            .collect();
        data.users = bundle.users.iter().map(|u| (u.uuid, u.clone())).collect();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::json::JsonStorage;
    use super::super::json::testutil::{TempDir, sample_bundle};
    use super::*;
    use crate::error::PermsError;
    use crate::model::Node;

    #[test]
    fn group_track_user_round_trip() {
        let store = MemoryStorage::new();
        let mut group = Group::new("admin");
        group.nodes.push(Node::permission("a.b", true));
        store.save_group(&group).expect("save");
        assert_eq!(store.load_groups().expect("load"), vec![group]);

        let track = Track::new("t");
        store.save_track(&track).expect("save");
        assert_eq!(store.load_tracks().expect("load"), vec![track]);

        let user = User::new(5, "Steve", "default");
        store.save_user(&user).expect("save");
        assert_eq!(store.load_user(5).expect("load"), Some(user));
        assert_eq!(store.load_user(6).expect("load"), None);
        assert_eq!(store.list_users().expect("list").len(), 1);
    }

    #[test]
    fn delete_of_missing_is_ok() {
        let store = MemoryStorage::new();
        store.delete_group("x").expect("group");
        store.delete_track("x").expect("track");
        store.delete_user(1).expect("user");
    }

    #[test]
    fn invalid_names_are_rejected() {
        let store = MemoryStorage::new();
        for name in ["../x", "a/b", "A", "", &"a".repeat(65)] {
            let group = Group {
                name: name.to_owned(),
                nodes: Vec::new(),
            };
            let track = Track {
                name: name.to_owned(),
                groups: Vec::new(),
            };
            assert!(matches!(
                store.save_group(&group),
                Err(PermsError::Invalid(_))
            ));
            assert!(matches!(
                store.save_track(&track),
                Err(PermsError::Invalid(_))
            ));
            assert!(matches!(
                store.delete_group(name),
                Err(PermsError::Invalid(_))
            ));
            assert!(matches!(
                store.delete_track(name),
                Err(PermsError::Invalid(_))
            ));
        }
        assert!(store.load_groups().expect("load").is_empty());
    }

    #[test]
    fn import_replaces_everything() {
        let store = MemoryStorage::new();
        store.save_group(&Group::new("old")).expect("save");
        store.save_user(&User::new(99, "Old", "old")).expect("save");
        store.import(&sample_bundle()).expect("import");
        let bundle = store.export().expect("export");
        assert!(bundle.groups.iter().all(|g| g.name != "old"));
        assert!(bundle.users.iter().all(|u| u.uuid != 99));
        assert_eq!(bundle.users.len(), 2);
    }

    #[test]
    fn invalid_import_changes_nothing() {
        let store = MemoryStorage::new();
        store.save_group(&Group::new("keep")).expect("save");
        let before = store.export().expect("export");
        let mut bad = sample_bundle();
        bad.groups[1].nodes.push(Node::parent("ghost"));
        assert!(matches!(store.import(&bad), Err(PermsError::Invalid(_))));
        let mut bad = sample_bundle();
        bad.users.push(User::new(7, "Dup", "default"));
        assert!(matches!(store.import(&bad), Err(PermsError::Invalid(_))));
        let mut bad = sample_bundle();
        bad.format = 9;
        assert!(matches!(store.import(&bad), Err(PermsError::Invalid(_))));
        assert_eq!(store.export().expect("export"), before);
    }

    #[test]
    fn matches_json_storage() {
        let dir = TempDir::new();
        let json = JsonStorage::open(dir.path()).expect("open");
        let memory = MemoryStorage::new();
        let bundle = sample_bundle();
        json.import(&bundle).expect("import");
        memory.import(&bundle).expect("import");
        assert_eq!(
            json.export().expect("export"),
            memory.export().expect("export")
        );
        assert_eq!(
            json.list_users().expect("list"),
            memory.list_users().expect("list")
        );
        assert_eq!(
            json.load_groups().expect("load"),
            memory.load_groups().expect("load")
        );
    }
}
