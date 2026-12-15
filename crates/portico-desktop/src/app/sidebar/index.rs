//! Row indices point into a single immutable backend snapshot, never a cloned profile book.
use super::*;
use crate::app::tags::tag_matches;
#[derive(Default)]
pub(in crate::app) struct TreeIndex {
    stamp: Option<(u64, usize, usize, bool)>,
    group: Option<portico_model::DynamicGroup>,
    pub(super) query: String,
    pub(super) paths: HashSet<String>,
    pub(super) roots: Vec<String>,
    pub(super) children: BTreeMap<String, Vec<String>>,
    pub(super) list: BTreeMap<String, Vec<usize>>,
    pub(super) root_profiles: Vec<usize>,
}
type FolderTags = BTreeMap<String, Vec<String>>;

fn folder_tag_matches(mut path: &str, tags: &FolderTags, needle: &str) -> bool {
    while !path.is_empty() {
        if tags
            .get(path)
            .is_some_and(|own| own.iter().any(|t| tag_matches(t, needle)))
        {
            return true;
        }
        let Some((parent, _)) = path.rsplit_once('/') else {
            break;
        };
        path = parent;
    }
    false
}

fn folder_matches(path: &str, tags: &FolderTags, query: &str) -> bool {
    query
        .split_whitespace()
        .all(|term| match term.strip_prefix('#') {
            Some(tag) => tag.is_empty() || folder_tag_matches(path, tags, tag),
            None => path.to_lowercase().contains(term),
        })
}

/// Each #term must match a profile tag or a tag on its folder path.
/// Plain terms still search protocol, name, host, folder and username.
fn matches_query(profile: &ProfileMeta, query: &str, tags: &FolderTags) -> bool {
    for token in query.split_whitespace() {
        if let Some(tag) = token.strip_prefix('#') {
            if tag.is_empty() {
                continue;
            }
            if !profile.tags.iter().any(|t| tag_matches(t, tag))
                && !folder_tag_matches(&profile.folder, tags, tag)
            {
                return false;
            }
            continue;
        }
        let protocol = match profile.protocol {
            Protocol::Ssh => "ssh",
            Protocol::Rdp => "rdp",
            Protocol::Telnet => "telnet",
        };
        let needle = token.to_lowercase();
        let hit = [
            protocol,
            &profile.name,
            &profile.host,
            &profile.folder,
            &profile.username,
        ]
        .iter()
        .any(|s| s.to_lowercase().contains(&needle));
        if !hit {
            return false;
        }
    }
    true
}
impl TreeIndex {
    pub(super) fn refresh(
        &mut self,
        epoch: u64,
        book: &portico_model::Snapshot,
        query: String,
        favorites: Option<&std::collections::BTreeSet<String>>,
        group: Option<&portico_model::DynamicGroup>,
    ) {
        let folders = &book.folders;
        let profiles = &book.profiles;
        let stamp = Some((epoch, folders.len(), profiles.len(), favorites.is_some()));
        if self.stamp == stamp && self.query == query && self.group.as_ref() == group {
            return;
        }
        let (paths, roots) = folder_paths(folders, profiles);
        let mut list = BTreeMap::new();
        for path in &paths {
            list.insert(path.clone(), vec![]);
        }
        let mut root_profiles = vec![];
        for (idx, profile) in profiles.iter().enumerate() {
            // `epoch` grows on every snapshot event, so an edited profile never
            // reuses the previous row list.
            if group.is_some_and(|rule| !rule.matches(profile))
                || favorites.is_some_and(|ids| !ids.contains(&profile.id))
                || (!query.is_empty() && !matches_query(profile, &query, &book.folder_tags))
            {
                continue;
            }
            if let Some(group) = list.get_mut(&profile.folder) {
                group.push(idx);
            } else {
                root_profiles.push(idx);
            }
        }
        // Keep only matching branches in restricted views. Compute this once
        // per refresh rather than scanning the book for each expanded folder.
        let mut roots = roots;
        let restricted = favorites.is_some() || group.is_some();
        if restricted || !query.is_empty() {
            let mut visible = HashSet::new();
            for (path, rows) in &list {
                if !rows.is_empty()
                    || (!restricted && folder_matches(path, &book.folder_tags, &query))
                {
                    let mut current = path.as_str();
                    while visible.insert(current.to_owned()) {
                        let Some((parent, _)) = current.rsplit_once('/') else {
                            break;
                        };
                        current = parent;
                    }
                }
            }
            roots.retain(|path| visible.contains(path));
            list.retain(|path, _| visible.contains(path));
        }
        let mut children: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for key in list.keys() {
            if let Some((parent, _)) = key.rsplit_once('/') {
                children.entry(parent.into()).or_default().push(key.clone());
            }
        }
        *self = Self {
            stamp,
            group: group.cloned(),
            query,
            paths,
            roots,
            list,
            root_profiles,
            children,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches_query(profile: &ProfileMeta, query: &str) -> bool {
        super::matches_query(profile, query, &FolderTags::new())
    }

    fn profile(name: &str, host: &str, tags: &[&str]) -> ProfileMeta {
        ProfileMeta {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            gateway: None,
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            id: format!("id-{name}"),
            name: name.into(),
            folder: String::new(),
            protocol: Protocol::Ssh,
            host: host.into(),
            port: 22,
            username: "qa".into(),
            has_password: false,
        }
    }

    #[test]
    fn text_token_matches_name_host_and_protocol() {
        let p = profile("База", "10.0.0.1", &[]);
        assert!(matches_query(&p, "база"));
        assert!(matches_query(&p, "10.0"));
        assert!(matches_query(&p, "ssh"));
        assert!(!matches_query(&p, "rdp"));
    }

    #[test]
    fn tag_token_matches_only_tags() {
        let p = profile("База", "10.0.0.1", &["отчёт"]);
        assert!(matches_query(&p, "#отчёт"));
        assert!(matches_query(&p, "#отч"));
        // `#` selects tags: the tag name alone is not searched as free text.
        assert!(!matches_query(&p, "#база"));
        assert!(matches_query(&p, "база #отчёт"));
    }

    #[test]
    fn every_token_must_match() {
        let p = profile("srv", "host", &["alpha", "beta"]);
        assert!(matches_query(&p, "#alpha #beta"));
        assert!(!matches_query(&p, "#alpha #gamma"));
        assert!(!matches_query(&p, "srv #gamma"));
        assert!(matches_query(&p, "  #alpha   srv  "));
    }

    #[test]
    fn bare_hash_and_empty_query_match_everything() {
        let p = profile("srv", "host", &[]);
        assert!(matches_query(&p, ""));
        assert!(matches_query(&p, "#"));
        assert!(matches_query(&p, "srv #"));
    }

    #[test]
    fn refresh_keeps_rows_outside_the_query() {
        let mut index = TreeIndex::default();
        let book = portico_model::Snapshot {
            profiles: vec![
                profile("prod-1", "h1", &["prod"]),
                profile("тест", "h2", &[]),
            ],
            ..Default::default()
        };
        index.refresh(1, &book, String::new(), None, None);
        assert_eq!(index.root_profiles, vec![0, 1]);
        index.refresh(2, &book, "#prod".into(), None, None);
        assert_eq!(index.root_profiles, vec![0]);
        index.refresh(3, &book, "тест".into(), None, None);
        assert_eq!(index.root_profiles, vec![1]);
        index.refresh(4, &book, String::new(), None, None);
        assert_eq!(index.root_profiles, vec![0, 1]);
        let ids = [book.profiles[1].id.clone()].into();
        index.refresh(4, &book, String::new(), Some(&ids), None);
        assert_eq!(index.root_profiles, vec![1]);
        let changed = [book.profiles[0].id.clone()].into();
        index.refresh(5, &book, String::new(), Some(&changed), None);
        assert_eq!(index.root_profiles, vec![0]);
    }

    #[test]
    fn folder_tags_filter_by_ancestor_without_changing_group_membership() {
        let mut index = TreeIndex::default();
        let mut book = portico_model::Snapshot {
            profiles: vec![
                profile("same", "one", &["dev"]),
                profile("same", "two", &["dev"]),
            ],
            folders: vec!["Empty".into()],
            folder_tags: [("Empty".into(), vec!["ops".into()])].into(),
            ..Default::default()
        };
        book.profiles[0].folder = "A/Sub".into();
        book.profiles[1].folder = "AA/Sub".into();
        for (epoch, path, row) in [(1, "A", 0), (2, "AA", 1)] {
            book.folder_tags.retain(|p, _| p == "Empty");
            book.folder_tags.insert(path.into(), vec!["ops".into()]);
            index.refresh(epoch, &book, "#ops".into(), None, None);
            assert_eq!(index.roots, [path, "Empty"]);
            assert_eq!(index.list[&format!("{path}/Sub")], [row]);
        }
        let mut group = portico_model::DynamicGroup {
            name: "Team".into(),
            tag: "ops".into(),
            protocol: Protocol::Ssh,
        };
        index.refresh(2, &book, "#ops".into(), None, Some(&group));
        assert!(index.roots.is_empty());
        group.tag = "dev".into();
        index.refresh(2, &book, "#ops #dev".into(), None, Some(&group));
        assert_eq!(index.roots, ["AA"]);
        assert_eq!(index.list["AA/Sub"], [1]);
    }

    #[test]
    fn dynamic_groups_switch_without_query_or_epoch_change() {
        let mut index = TreeIndex::default();
        let mut book = portico_model::Snapshot {
            profiles: vec![
                profile("same", "a", &["ops"]),
                profile("same", "b", &["devops"]),
            ],
            ..Default::default()
        };
        book.profiles[1].id = "second".into();
        let mut rule = portico_model::DynamicGroup {
            name: "Team".into(),
            tag: "ops".into(),
            protocol: Protocol::Ssh,
        };
        for (tag, row) in [("ops", 0), ("devops", 1), ("ops", 0)] {
            rule.tag = tag.into();
            index.refresh(1, &book, "same".into(), None, Some(&rule));
            assert_eq!(index.root_profiles, [row]);
        }
    }
}
