//! Row indices point into a single immutable backend snapshot, never a cloned profile book.
use super::*;
use crate::app::tags::tag_matches;
#[derive(Default)]
pub(in crate::app) struct TreeIndex {
    stamp: Option<(u64, usize, usize)>,
    pub(super) query: String,
    pub(super) paths: HashSet<String>,
    pub(super) roots: Vec<String>,
    pub(super) children: BTreeMap<String, Vec<String>>,
    pub(super) list: BTreeMap<String, Vec<usize>>,
    pub(super) root_profiles: Vec<usize>,
}
/// One query token matches when it is a case-insensitive substring of the
/// protocol, name, host, folder or username, or of one of the profile's tags.
///
/// A token written `#метка` filters on tags only; a bare `#` is ignored.
/// Every token must match, so `#prod база` narrows in both directions.
fn matches_query(profile: &ProfileMeta, query: &str) -> bool {
    for token in query.split_whitespace() {
        if let Some(tag) = token.strip_prefix('#') {
            if tag.is_empty() {
                continue;
            }
            if !profile.tags.iter().any(|t| tag_matches(t, tag)) {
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
        folders: &[String],
        profiles: &[ProfileMeta],
        query: String,
    ) {
        let stamp = Some((epoch, folders.len(), profiles.len()));
        if self.stamp == stamp && self.query == query {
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
            if !query.is_empty() && !matches_query(profile, &query) {
                continue;
            }
            if let Some(group) = list.get_mut(&profile.folder) {
                group.push(idx);
            } else {
                root_profiles.push(idx);
            }
        }
        let mut children: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for key in list.keys() {
            if let Some((parent, _)) = key.rsplit_once('/') {
                children.entry(parent.into()).or_default().push(key.clone());
            }
        }
        *self = Self {
            stamp,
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
        let book = vec![
            profile("prod-1", "h1", &["prod"]),
            profile("тест", "h2", &[]),
        ];
        index.refresh(1, &[], &book, String::new());
        assert_eq!(index.root_profiles, vec![0, 1]);
        index.refresh(2, &[], &book, "#prod".into());
        assert_eq!(index.root_profiles, vec![0]);
        index.refresh(3, &[], &book, "тест".into());
        assert_eq!(index.root_profiles, vec![1]);
        index.refresh(4, &[], &book, String::new());
        assert_eq!(index.root_profiles, vec![0, 1]);
    }
}
