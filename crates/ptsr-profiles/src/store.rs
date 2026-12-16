use ptsr_model::{
    AccountMeta, PasswordChange, ProfileDraft, ProfileMeta, Protocol, SecretText, Settings,
    Snapshot,
};
use std::{
    collections::HashSet,
    fmt,
    fs::File,
    path::{Path, PathBuf},
};

use crate::{Error, Result, data::*, storage, vault::Credential};

mod macros;
mod rdp;
mod recovery;

const DB_FILE: &str = "profiles-v1.json";
const PINS_FILE: &str = "ssh-pins-v1.json";
/// Workspace pane layout: a tiny printable record, not part of the profile database.
const LAYOUT_FILE: &str = "layout-v1.txt";
const MAX_LAYOUT: usize = 4096;
/// Saved SSH forward rules; the model owns the format, the store only keeps bytes.
const FORWARDS_FILE: &str = "forwards-v1.txt";
const MAX_FORWARDS: usize = ptsr_model::MAX_FORWARD_RECORD;
/// SSH key descriptions only. Never read the referenced private key files.
const KEYS_FILE: &str = "keys-v1.txt";

/// Exclusive process lock for a dedicated store directory, not an OS privilege boundary.
/// Never expose the store or its transport-only method directly to UI/IPC.
pub struct Store {
    root: PathBuf,
    _lock: File,
    db: Database,
    shelf: macros::Shelf,
    rdp: rdp::Trust,
    pins: Pins,
    key_record: Option<String>,
    raw_db: Option<Vec<u8>>,
    raw_pins: Option<Vec<u8>>,
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Store { [redacted] }")
    }
}

impl Store {
    /// Open a process-exclusive store in a user-private directory. Corrupt files are not repaired or replaced.
    pub fn open(path: &Path) -> Result<Self> {
        let (root, lock) = storage::locked_directory(path)?;
        let raw_db = storage::read_raw(&root.join(DB_FILE))?;
        let raw_pins = storage::read_raw(&root.join(PINS_FILE))?;
        let db: Database = storage::decode(&raw_db)?.unwrap_or_default();
        let pins: Pins = storage::decode(&raw_pins)?.unwrap_or_else(|| Pins {
            version: 1,
            entries: Vec::new(),
        });
        validate_database(&db).map_err(|_| Error::InvalidStore)?;
        validate_pins(&pins).map_err(|_| Error::InvalidStore)?;
        // A corrupt blob, edited destination or inaccessible vault must not become a fresh store.
        for profile in &db.profiles {
            if let Some(password) = &profile.password {
                password.verify(
                    &profile
                        .fields
                        .password_binding(&profile.id, profile.gateway.as_deref()),
                )?;
            }
        }
        for account in &db.accounts {
            account.password.verify(&account_binding(&account.meta))?;
        }
        let shelf = macros::Shelf::open(&root)?;
        let rdp = rdp::Trust::open(&root)?;
        Ok(Self {
            rdp,
            shelf,
            key_record: load_key_record(&root),
            root,
            _lock: lock,
            db,
            pins,
            raw_db,
            raw_pins,
        })
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            dynamic_groups: self.db.dynamic_groups.clone(),
            folder_tags: self.db.folder_tags.clone(),
            recent: self.db.recent.clone(),
            favorites: self
                .db
                .profiles
                .iter()
                .filter(|p| p.favorite)
                .map(|p| p.id.clone())
                .collect(),
            macros: self.shelf.metadata(),
            accounts: self
                .db
                .accounts
                .iter()
                .map(|account| account.meta.clone())
                .collect(),
            profiles: self.db.profiles.iter().map(Profile::meta).collect(),
            folders: folder_set(&self.db)
                .into_iter()
                .map(str::to_owned)
                .collect(),
            settings: self.db.settings.clone(),
        }
    }

    pub fn create_account(
        &mut self,
        name: String,
        username: String,
        password: SecretText,
    ) -> Result<AccountMeta> {
        self.check_unchanged()?;
        let meta = self.new_account_meta(&name, username)?;
        let password = Credential::seal(password.expose(), &account_binding(&meta))?;
        self.insert_account(meta, password)
    }

    pub fn edit_account(
        &mut self,
        id: &str,
        name: String,
        username: String,
        password: Option<SecretText>,
    ) -> Result<AccountMeta> {
        self.check_unchanged()?;
        let index = account_index(&self.db, id)?;
        let old = &self.db.accounts[index];
        let name = self.account_name(&name, Some(id))?;
        check_username(&username, true)?;
        let meta = AccountMeta {
            id: id.into(),
            name,
            username,
        };
        let password = match password {
            Some(secret) => Credential::seal(secret.expose(), &account_binding(&meta))?,
            None if meta.username == old.meta.username => old.password.clone(),
            None => return Err(Error::ConsentRequired),
        };
        let mut next = self.db.clone();
        next.accounts[index] = Account {
            meta: meta.clone(),
            password,
        };
        self.commit(next)?;
        Ok(meta)
    }

    pub fn remove_account_checked(&mut self, expected: &AccountMeta) -> Result<()> {
        if !self.db.accounts.iter().any(|a| a.meta == *expected) {
            return Err(Error::DeleteTargetChanged);
        }
        self.remove_account(&expected.id)
    }

    pub fn remove_account(&mut self, id: &str) -> Result<()> {
        let index = account_index(&self.db, id)?;
        let mut next = self.db.clone();
        next.accounts.remove(index);
        self.commit(next)
    }

    pub fn promote_profile(&mut self, id: &str, name: String) -> Result<AccountMeta> {
        self.check_unchanged()?;
        let row = &self.db.profiles[profile_index(&self.db, id)?];
        let password = row
            .password
            .as_ref()
            .filter(|_| row.fields.supports_book())
            .ok_or(Error::NoPassword)?;
        let meta = self.new_account_meta(&name, row.fields.username.clone())?;
        let copy = password.copy_for(
            &row.fields.password_binding(id, row.gateway.as_deref()),
            &account_binding(&meta),
        )?;
        self.insert_account(meta, copy)
    }

    pub fn save_profile(
        &mut self,
        draft: ProfileDraft,
        password: PasswordChange,
    ) -> Result<ProfileMeta> {
        self.check_unchanged()?;
        let mut next = self.db.clone();
        let meta = self.apply_draft(&mut next, draft, password)?;
        self.commit(next)?;
        Ok(meta)
    }

    /// Apply one draft to `db` without writing: the single place that validates a
    /// profile identity and seals or keeps its credential. Reads the previous row
    /// from `db`, so a batch can chain several drafts against one working copy
    /// without cloning the whole database per draft.
    fn apply_draft(
        &self,
        db: &mut Database,
        draft: ProfileDraft,
        password: PasswordChange,
    ) -> Result<ProfileMeta> {
        let index = draft
            .id
            .as_deref()
            .map(|id| profile_index(db, id))
            .transpose()?;
        let id = draft.id.clone().unwrap_or_else(new_id);
        let gateway = draft.gateway.clone();
        let fields = SessionFields::from_draft(draft)?;
        let previous = index.map(|i| &db.profiles[i]);
        let destination_changed = previous.is_some_and(|old| {
            old.gateway != gateway
                || !fields.matches(
                    old.fields.protocol.into(),
                    &old.fields.host,
                    old.fields.port,
                    &old.fields.username,
                )
        });
        // A folder grant is independent of the password decision. Do not edit
        // the separate grants file as part of a (possibly rejected) batch.
        if destination_changed && self.has_rdp_share(&id) {
            return Err(Error::RdpShareActive);
        }
        // Consent must be given in a separate edit of the new destination.
        if destination_changed
            && fields.protocol == ProtocolKey::Rdp
            && fields.rdp_options.clipboard.advertised()
        {
            return Err(Error::RdpTextSharingActive);
        }
        let credential = match password {
            PasswordChange::Clear => None,
            PasswordChange::Keep => {
                let saved = previous.and_then(|old| old.password.as_ref());
                if destination_changed && saved.is_some() {
                    return Err(Error::ConsentRequired);
                }
                saved.cloned()
            }
            PasswordChange::New(secret) => {
                check_username(&fields.username, true)?;
                Some(Credential::seal(
                    secret.expose(),
                    &fields.password_binding(&id, gateway.as_deref()),
                )?)
            }
            PasswordChange::FromAccount(account_id) => {
                if !fields.supports_book() {
                    return Err(Error::InvalidInput("account protocol"));
                }
                let account = &db.accounts[account_index(db, &account_id)?];
                if account.meta.username != fields.username {
                    return Err(Error::AccountMismatch);
                }
                Some(account.password.copy_for(
                    &account_binding(&account.meta),
                    &fields.password_binding(&id, gateway.as_deref()),
                )?)
            }
        };
        let row = Profile {
            favorite: index.is_some_and(|i| db.profiles[i].favorite),
            gateway,
            id,
            fields,
            password: credential,
        };
        let meta = row.meta();
        if let Some(index) = index {
            db.profiles[index] = row;
        } else {
            db.profiles.push(row);
        }
        Ok(meta)
    }

    /// Save several drafts in one write. Validation of every draft happens on a
    /// working copy first; a failure leaves the file and the live database
    /// untouched, so a group edit is all-or-nothing. Passwords are kept, never
    /// replaced: a draft whose endpoint changed is refused instead of silently
    /// dropping its saved credential.
    pub fn save_profiles(&mut self, drafts: Vec<ProfileDraft>) -> Result<Vec<ProfileMeta>> {
        if drafts.is_empty() {
            return Err(Error::InvalidInput("empty batch"));
        }
        self.check_unchanged()?;
        let mut next = self.db.clone();
        let mut metas = Vec::with_capacity(drafts.len());
        for draft in drafts {
            metas.push(self.apply_draft(&mut next, draft, PasswordChange::Keep)?);
        }
        self.commit(next)?;
        Ok(metas)
    }

    pub fn add_dynamic_group(&mut self, group: ptsr_model::DynamicGroup) -> Result<()> {
        if !group.can_add_to(&self.db.dynamic_groups) {
            return Err(Error::InvalidInput("dynamic_group"));
        }
        let mut next = self.db.clone();
        next.dynamic_groups.push(group);
        self.commit(next)
    }

    pub fn remove_dynamic_group(&mut self, group: &ptsr_model::DynamicGroup) -> Result<()> {
        // A stale menu must not remove a different rule with the same name.
        let index = self
            .db
            .dynamic_groups
            .iter()
            .position(|g| g == group)
            .ok_or(Error::InvalidInput("dynamic_group"))?;
        let mut next = self.db.clone();
        next.dynamic_groups.remove(index);
        self.commit(next)
    }

    pub fn set_favorite(&mut self, id: &str, enabled: bool) -> Result<()> {
        let index = profile_index(&self.db, id)?;
        if self.db.profiles[index].favorite == enabled {
            return self.check_unchanged();
        }
        let mut next = self.db.clone();
        next.profiles[index].favorite = enabled;
        self.commit(next)
    }

    /// A pane can finish after the profile or its parent folder was deleted.
    pub fn record_session(&mut self, id: &str, elapsed_ms: u64) -> Result<()> {
        if !self.db.profiles.iter().any(|row| row.id == id) {
            return Ok(());
        }
        let mut next = self.db.clone();
        next.recent.retain(|(key, _)| key != id);
        next.recent.insert(0, (id.to_owned(), elapsed_ms));
        next.recent.truncate(ptsr_model::RECENT_LIMIT);
        self.commit(next)
    }

    /// Check the confirmed row before any side effect, including drive revocation.
    pub fn delete_profile_checked(&mut self, expected: &ProfileMeta) -> Result<()> {
        self.check_unchanged()?;
        let current = self.db.profiles.iter().find(|p| p.id == expected.id);
        if current.is_none_or(|p| p.meta() != *expected) {
            return Err(Error::DeleteTargetChanged);
        }
        self.delete_profile(&expected.id)
    }

    pub fn delete_profile(&mut self, id: &str) -> Result<()> {
        let index = profile_index(&self.db, id)?;
        let mut next = self.db.clone();
        next.profiles.remove(index);
        next.recent.retain(|(key, _)| key != id);
        // The drive consent goes with the profile it was given for; a later row
        // that reuses the folder is a new identity and starts refused.
        self.clear_rdp_share(id)?;
        self.commit(next)
    }

    /// Use a profile password only after the trusted transport has matched the actual endpoint
    /// and completed the applicable SSH host-key or RDP TLS verification. The supplied tuple is
    /// checked byte-for-byte; callbacks must not log, export or retain the borrowed password.
    pub fn with_transport_password<R>(
        &self,
        id: &str,
        protocol: Protocol,
        host: &str,
        port: u16,
        username: &str,
        callback: impl FnOnce(Option<&str>) -> R,
    ) -> Result<R> {
        self.check_unchanged()?;
        let row = &self.db.profiles[profile_index(&self.db, id)?];
        if !row.fields.matches(protocol, host, port, username) {
            return Err(Error::DestinationMismatch);
        }
        row.use_password(callback)
    }

    /// Return the exact host/port's prior SSH pin. `None` is not trust.
    pub fn ssh_pin(&self, host: &str, port: u16) -> Result<Option<&str>> {
        check_host(host, port)?;
        self.check_unchanged()?;
        Ok(self.pin_for(host, port).map(|p| p.fingerprint.as_str()))
    }

    /// Persist the fingerprint only after explicit user approval of that exact live SSH handshake.
    /// A repeat of the same pin is a no-op; a different pin is always refused.
    pub fn pin_ssh_key(&mut self, host: &str, port: u16, fingerprint: &str) -> Result<()> {
        check_host(host, port)?;
        check_fingerprint(fingerprint)?;
        self.check_unchanged()?;
        if let Some(existing) = self.pin_for(host, port) {
            return if existing.fingerprint == fingerprint {
                Ok(())
            } else {
                Err(Error::PinConflict)
            };
        }
        if self.pins.entries.len() >= MAX_ROWS {
            return Err(Error::Limit);
        }
        let mut next = self.pins.clone();
        next.entries.push(Pin {
            host: host.into(),
            port,
            fingerprint: fingerprint.into(),
        });
        self.commit_ssh_pins(next)
    }

    /// Count the saved policies, not the rights negotiated by any live pane.
    /// The recovery directory is independent of the book and both pin files.
    pub fn security_overview(&self) -> Result<ptsr_model::SecurityOverview> {
        self.check_unchanged()?;
        let mut to_remote = 0;
        let mut to_local = 0;
        for profile in &self.db.profiles {
            if matches!(profile.fields.protocol, ProtocolKey::Rdp) {
                let policy = profile.fields.rdp_options.clipboard;
                to_remote += usize::from(policy.to_remote);
                to_local += usize::from(policy.to_local);
            }
        }
        Ok(ptsr_model::SecurityOverview {
            ssh_pins: self.pins.entries.len(),
            rdp_pins: self.rdp.pin_count(),
            drives: self.rdp.drive_overview(),
            to_remote,
            to_local,
            drafts_used: self
                .draft_inventory()
                .ok()
                .map(|inventory| inventory.used()),
        })
    }

    /// Only the current book is written. The confirmation is a precondition,
    /// never a source of replacement data or new permissions.
    pub fn revoke_rdp_text(&mut self, expected: &[ProfileMeta]) -> Result<()> {
        if expected.is_empty() || !self.snapshot().sharing_rdp_text().eq(expected) {
            return Err(Error::ChangedOnDisk);
        }
        let mut next = self.db.clone();
        for row in &mut next.profiles {
            if row.fields.protocol == ProtocolKey::Rdp
                && row.fields.rdp_options.clipboard.advertised()
            {
                row.fields.rdp_options.clipboard = Default::default();
            }
        }
        self.commit(next)
    }

    /// All trusted SSH endpoints, including those without a saved profile.
    pub fn ssh_pins(&self) -> Result<Vec<(String, u16, String)>> {
        self.check_unchanged()?;
        let mut rows: Vec<_> = self
            .pins
            .entries
            .iter()
            .map(|p| (p.host.clone(), p.port, p.fingerprint.clone()))
            .collect();
        rows.sort_unstable();
        Ok(rows)
    }

    /// Never replace trust implicitly: revoke only the exact key shown to the user.
    pub fn forget_ssh_pin(&mut self, host: &str, port: u16, expected: &str) -> Result<()> {
        check_fingerprint(expected)?;
        if self.ssh_pin(host, port)?.ok_or(Error::NotFound)? != expected {
            return Err(Error::PinConflict);
        }
        let mut next = self.pins.clone();
        next.entries.retain(|p| p.host != host || p.port != port);
        self.commit_ssh_pins(next)
    }

    fn commit_ssh_pins(&mut self, next: Pins) -> Result<()> {
        let raw = storage::replace(&self.root, PINS_FILE, &next, self.raw_pins.is_some())?;
        self.pins = next;
        self.raw_pins = Some(raw);
        Ok(())
    }

    pub fn add_folder(&mut self, path: &str) -> Result<()> {
        let path = folder_path(path)?;
        if path.is_empty() {
            return Err(Error::InvalidInput("folder"));
        }
        let mut next = self.db.clone();
        next.folders.insert(path);
        self.commit(next)
    }

    pub fn set_folder_tags(&mut self, path: &str, tags: &[String]) -> Result<()> {
        let path = folder_path(path)?;
        if !folder_set(&self.db).contains(path.as_str()) {
            return Err(Error::NotFound);
        }
        let tags = normalize_tags(tags);
        let mut next = self.db.clone();
        if tags.is_empty() {
            next.folder_tags.remove(&path);
        } else {
            // A tagged implicit parent must survive moving its last child out.
            next.folders.insert(path.clone());
            next.folder_tags.insert(path, tags);
        }
        self.commit(next)
    }

    pub fn rename_folder(&mut self, path: &str, name: &str) -> Result<()> {
        let from = folder_path(path)?;
        let name = name.trim();
        check_segment(name)?;
        let parent = from.rsplit_once('/').map_or("", |(p, _)| p);
        let to = join_folder(parent, name);
        self.relocate_folder(&from, &to)
    }

    pub fn move_folder(&mut self, path: &str, parent: &str) -> Result<()> {
        let from = folder_path(path)?;
        let parent = folder_path(parent)?;
        if !parent.is_empty() && !folder_set(&self.db).contains(parent.as_str()) {
            return Err(Error::NotFound);
        }
        let name = from.rsplit('/').next().unwrap_or_default();
        let to = join_folder(&parent, name);
        self.relocate_folder(&from, &to)
    }

    /// Move one saved connection to another existing folder (empty = root) in
    /// one transaction. Identity, saved password and host pins are untouched;
    /// only `folder` changes. A name already used in the target folder is
    /// refused so the tree never shows two indistinguishable rows.
    pub fn move_profile(&mut self, id: &str, folder: &str) -> Result<()> {
        self.check_unchanged()?;
        let folder = folder_path(folder)?;
        if !folder.is_empty() && !folder_set(&self.db).contains(folder.as_str()) {
            return Err(Error::NotFound);
        }
        let index = profile_index(&self.db, id)?;
        if self.db.profiles[index].fields.folder == folder {
            return Ok(());
        }
        let name = &self.db.profiles[index].fields.name;
        if self
            .db
            .profiles
            .iter()
            .enumerate()
            .any(|(i, row)| i != index && row.fields.folder == folder && &row.fields.name == name)
        {
            return Err(Error::DuplicateName);
        }
        let mut next = self.db.clone();
        next.profiles[index].fields.folder = folder;
        self.commit(next)
    }

    /// Copy one saved connection under a new identity in the same folder. The name is
    /// made unique inside that folder and the saved password is re-bound to the copy
    /// inside the store, so no secret material reaches the caller. Host pins stay
    /// attached to the original endpoint and are not duplicated.
    pub fn duplicate_profile(&mut self, id: &str) -> Result<ProfileMeta> {
        self.check_unchanged()?;
        let source = &self.db.profiles[profile_index(&self.db, id)?];
        let folder = source.fields.folder.clone();
        let mut used: HashSet<String> = self
            .db
            .profiles
            .iter()
            .filter(|row| row.fields.folder == folder)
            .map(|row| row.fields.name.clone())
            .collect();
        let row = copy_row(source, &folder, &mut used)?;
        let meta = row.meta();
        if self.db.profiles.len() >= MAX_ROWS {
            return Err(Error::Limit);
        }
        let mut next = self.db.clone();
        next.profiles.push(row);
        self.commit(next)?;
        Ok(meta)
    }

    /// Copy a folder with its subfolders and connections beside the original, in one
    /// transaction. Every copied connection gets its own identity and a password
    /// re-bound to it; the source folder and its rows are left untouched.
    pub fn duplicate_folder(&mut self, path: &str) -> Result<String> {
        self.check_unchanged()?;
        let path = folder_path(path)?;
        let known = folder_set(&self.db);
        if path.is_empty() || !known.contains(path.as_str()) {
            return Err(Error::NotFound);
        }
        let parent = path.rsplit_once('/').map_or("", |(p, _)| p);
        let base = path.rsplit('/').next().unwrap_or_default();
        let target = free_folder_name(&known, parent, base)?;
        let mut next = self.db.clone();
        for folder in &known {
            if within(folder, &path) {
                next.folders.insert(replace_prefix(folder, &path, &target));
            }
        }
        let mut used: std::collections::HashMap<String, HashSet<String>> = next
            .profiles
            .iter()
            .fold(std::collections::HashMap::new(), |mut map, row| {
                map.entry(row.fields.folder.clone())
                    .or_default()
                    .insert(row.fields.name.clone());
                map
            });
        let mut added = 0usize;
        for row in &self.db.profiles {
            if !within(&row.fields.folder, &path) {
                continue;
            }
            let folder = replace_prefix(&row.fields.folder, &path, &target);
            let slot = used.entry(folder.clone()).or_default();
            let copy = copy_row(row, &folder, slot)?;
            next.profiles.push(copy);
            added += 1;
        }
        if self.db.profiles.len() + added > MAX_ROWS || folder_set(&next).len() > MAX_ROWS {
            return Err(Error::Limit);
        }
        self.commit(next)?;
        Ok(target)
    }

    /// Compare the confirmed subtree while holding the same writer as the deletion.
    pub fn delete_folder_checked(&mut self, expected: &ptsr_model::FolderDeletion) -> Result<()> {
        if folder_path(&expected.path)? != expected.path || !expected.matches(&self.snapshot()) {
            return Err(Error::DeleteTargetChanged);
        }
        self.delete_folder(&expected.path)
    }

    /// Revoke the subtree's grants before removing its entries from the book.
    /// If the separate book write fails, the grants stay revoked.
    pub fn delete_folder(&mut self, path: &str) -> Result<()> {
        let path = folder_path(path)?;
        if path.is_empty() || !folder_set(&self.db).contains(path.as_str()) {
            return Err(Error::NotFound);
        }
        let mut next = self.db.clone();
        next.folders.retain(|p| !within(p, &path));
        next.folder_tags.retain(|p, _| !within(p, &path));
        let removed: HashSet<_> = next
            .profiles
            .extract_if(.., |p| within(&p.fields.folder, &path))
            .map(|p| p.id)
            .collect();
        next.recent
            .retain(|(id, _)| next.profiles.iter().any(|row| row.id == *id));
        self.clear_rdp_shares_if(|id| removed.contains(id))?;
        self.commit(next)
    }

    pub fn save_settings(&mut self, settings: Settings) -> Result<()> {
        if !settings.valid() {
            return Err(Error::InvalidInput("settings"));
        }
        let mut next = self.db.clone();
        next.settings = settings;
        self.commit(next)
    }

    /// The persisted pane layout record, or an empty string when absent/unreadable.
    pub fn layout(&self) -> String {
        self.layout_record().unwrap_or_default()
    }

    /// Only absence is an editable blank. The desktop validates the layout grammar.
    pub fn layout_record(&self) -> Option<String> {
        match storage::read_raw(&self.root.join(LAYOUT_FILE)).ok()? {
            None => Some(String::new()),
            Some(bytes) => String::from_utf8(bytes)
                .ok()
                .filter(|s| !s.is_empty() && layout_text_ok(s)),
        }
    }

    /// Refuse prior changes, including deletion. This is not an atomic compare-and-swap.
    pub fn save_layout_checked(&mut self, text: &str, expected: &str) -> Result<()> {
        if text.is_empty() || !layout_text_ok(text) {
            return Err(Error::InvalidInput("layout"));
        }
        self.check_unchanged()?;
        if self.layout_record().as_deref() != Some(expected) {
            return Err(Error::ChangedOnDisk);
        }
        storage::replace_bytes(
            &self.root,
            LAYOUT_FILE,
            text.as_bytes(),
            !expected.is_empty(),
        )
    }

    /// Stores the layout record verbatim. Rejects anything that is not plain printable
    /// text, so a malformed record can never reach the disk through this path.
    pub fn save_layout(&mut self, text: &str) -> Result<()> {
        if !layout_text_ok(text) {
            return Err(Error::InvalidInput("layout"));
        }
        self.check_unchanged()?;
        let exists = self.root.join(LAYOUT_FILE).is_file();
        storage::replace_bytes(&self.root, LAYOUT_FILE, text.as_bytes(), exists)
    }

    /// Only a missing file is a new, editable list. A present record must be
    /// valid in its entirety before the controller may use or replace it.
    pub fn forward_record(&self) -> Option<String> {
        match storage::read_raw(&self.root.join(FORWARDS_FILE)).ok()? {
            None => Some(String::new()),
            Some(bytes) => String::from_utf8(bytes).ok().filter(|s| valid_forwards(s)),
        }
    }

    /// Compare the exact document delivered to the UI before replacing it.
    /// This detects prior edits, not a race between the check and the rename.
    pub fn save_forwards_checked(&mut self, text: &str, expected: &str) -> Result<()> {
        if !valid_forwards(text) {
            return Err(Error::InvalidInput("forwards"));
        }
        self.check_unchanged()?;
        if self.forward_record().as_deref() != Some(expected) {
            return Err(Error::ChangedOnDisk);
        }
        storage::replace_bytes(
            &self.root,
            FORWARDS_FILE,
            text.as_bytes(),
            !expected.is_empty(),
        )
    }

    /// The persisted saved-forward-rules record, or an empty string when
    /// absent/unreadable. A foreign, oversized or non-UTF-8 file is treated as
    /// "no saved rules", never repaired: the model refuses a bad file instead of
    /// dropping half of it.
    pub fn forwards(&self) -> String {
        match storage::read_raw(&self.root.join(FORWARDS_FILE)) {
            Ok(Some(bytes)) if bytes.len() <= MAX_FORWARDS => match String::from_utf8(bytes) {
                Ok(text) if forwards_text_ok(&text) => text,
                _ => String::new(),
            },
            _ => String::new(),
        }
    }

    /// Stores the saved-forward-rules record verbatim. Rejects anything that is
    /// not plain printable ASCII or a newline, so a malformed record can never
    /// reach the disk through this path.
    pub fn save_forwards(&mut self, text: &str) -> Result<()> {
        if !forwards_text_ok(text) {
            return Err(Error::InvalidInput("forwards"));
        }
        self.check_unchanged()?;
        let exists = self.root.join(FORWARDS_FILE).is_file();
        storage::replace_bytes(&self.root, FORWARDS_FILE, text.as_bytes(), exists)
    }

    /// The persisted key-list record.
    ///
    /// `Some(text)` is a record this process read: a valid `ptsr-keys;1`
    /// document, or an empty string when the file does not exist yet. `None`
    /// means the file exists but is foreign, oversized or not UTF-8 — the UI
    /// then treats the list as read-only, because writing would destroy a file
    /// that could not be read.
    pub fn keys(&self) -> Option<String> {
        self.key_record.clone()
    }

    /// Check the document and the previously read bytes before replacing it.
    pub fn save_keys(&mut self, text: &str) -> Result<()> {
        if !valid_keys(text) {
            return Err(Error::InvalidInput("keys"));
        }
        self.check_unchanged()?;
        let expected = self.key_record.as_deref().ok_or(Error::InvalidStore)?;
        let current = storage::read_raw(&self.root.join(KEYS_FILE))?;
        let before = (!expected.is_empty()).then_some(expected.as_bytes());
        if current.as_deref() != before {
            return Err(Error::ChangedOnDisk);
        }
        storage::replace_bytes(&self.root, KEYS_FILE, text.as_bytes(), current.is_some())?;
        self.key_record = Some(text.to_owned());
        Ok(())
    }

    pub fn export_metadata(&self) -> Result<MetadataExport> {
        if self.db.profiles.iter().any(|p| p.gateway.is_some()) {
            return Err(Error::InvalidInput(
                "this export format cannot represent an SSH gateway",
            ));
        }
        Ok(MetadataExport {
            format: EXPORT_FORMAT.into(),
            folders: self.db.folders.clone(),
            sessions: self
                .db
                .profiles
                .iter()
                .map(|row| row.fields.clone())
                .collect(),
        })
    }

    /// Import metadata only. Existing rows are not changed and pins are not considered or written.
    pub fn import_metadata(&mut self, data: MetadataExport) -> Result<usize> {
        if data.format != EXPORT_FORMAT {
            return Err(Error::InvalidInput("import format"));
        }
        if data.sessions.len() > MAX_ROWS || data.folders.len() > MAX_ROWS {
            return Err(Error::Limit);
        }
        let mut next = self.db.clone();
        let mut known: HashSet<_> = next
            .profiles
            .iter()
            .map(|p| p.fields.import_identity())
            .collect();
        let mut count = 0;
        for mut fields in data.sessions {
            fields.validate()?;
            if known.insert(fields.import_identity()) {
                // A portable profile cannot grant access to this machine's clipboard.
                if fields.protocol == ProtocolKey::Rdp {
                    fields.rdp_options.clipboard = Default::default();
                }
                next.profiles.push(Profile {
                    favorite: false,
                    gateway: None,
                    id: new_id(),
                    fields,
                    password: None,
                });
                count += 1;
            }
        }
        next.folders.extend(data.folders);
        if count == 0 && next.folders == self.db.folders {
            return self.check_unchanged().map(|()| 0);
        }
        self.commit(next)?;
        Ok(count)
    }

    fn pin_for(&self, host: &str, port: u16) -> Option<&Pin> {
        self.pins
            .entries
            .iter()
            .find(|p| p.host == host && p.port == port)
    }

    fn account_name(&self, name: &str, excluding: Option<&str>) -> Result<String> {
        let name = name.trim();
        check_name(name, 160)?;
        let lower = name.to_lowercase();
        if self
            .db
            .accounts
            .iter()
            .any(|a| Some(a.meta.id.as_str()) != excluding && a.meta.name.to_lowercase() == lower)
        {
            return Err(Error::DuplicateName);
        }
        Ok(name.into())
    }

    fn new_account_meta(&self, name: &str, username: String) -> Result<AccountMeta> {
        check_username(&username, true)?;
        Ok(AccountMeta {
            id: new_id(),
            name: self.account_name(name, None)?,
            username,
        })
    }

    fn insert_account(&mut self, meta: AccountMeta, password: Credential) -> Result<AccountMeta> {
        let mut next = self.db.clone();
        next.accounts.push(Account {
            meta: meta.clone(),
            password,
        });
        self.commit(next)?;
        Ok(meta)
    }

    fn relocate_folder(&mut self, from: &str, to: &str) -> Result<()> {
        let known = folder_set(&self.db);
        if from.is_empty() || !known.contains(from) {
            return Err(Error::NotFound);
        }
        if from == to {
            return self.check_unchanged();
        }
        if within(to, from) {
            return Err(Error::InvalidInput("folder destination"));
        }
        if known.contains(to) {
            return Err(Error::DuplicateName);
        }
        let remap = |path: &str| {
            if within(path, from) {
                format!("{to}{}", &path[from.len()..])
            } else {
                path.to_owned()
            }
        };
        let mut next = self.db.clone();
        next.folders = self.db.folders.iter().map(|p| remap(p)).collect();
        next.folder_tags = next
            .folder_tags
            .into_iter()
            .map(|(path, tags)| (remap(&path), tags))
            .collect();
        for row in &mut next.profiles {
            row.fields.folder = remap(&row.fields.folder);
        }
        self.commit(next)
    }

    fn check_unchanged(&self) -> Result<()> {
        if storage::read_raw(&self.root.join(DB_FILE))? != self.raw_db
            || storage::read_raw(&self.root.join(PINS_FILE))? != self.raw_pins
            || !self.rdp.unchanged(&self.root)?
        {
            return Err(Error::ChangedOnDisk);
        }
        Ok(())
    }

    fn commit(&mut self, next: Database) -> Result<()> {
        self.check_unchanged()?;
        validate_database(&next)?;
        let raw = storage::replace(&self.root, DB_FILE, &next, self.raw_db.is_some())?;
        self.db = next;
        self.raw_db = Some(raw);
        Ok(())
    }
}

/// The layout record is machine-written plain text: bounded, printable or newline only.
/// Anything else is refused on write and ignored on read, so no binary reaches the file.
fn layout_text_ok(text: &str) -> bool {
    text.len() <= MAX_LAYOUT && text.chars().all(|c| c == '\n' || (' '..='~').contains(&c))
}

fn valid_forwards(text: &str) -> bool {
    forwards_text_ok(text) && ptsr_model::ForwardList::parse(text).is_ok()
}

/// The legacy text API only checks the byte limit and printable characters.
fn forwards_text_ok(text: &str) -> bool {
    text.len() <= MAX_FORWARDS && text.chars().all(|c| c == '\n' || (' '..='~').contains(&c))
}

fn valid_keys(text: &str) -> bool {
    !text.is_empty() && ptsr_model::keys::KeyList::parse(text).is_ok()
}

// A missing file is a new catalog; an existing zero-byte or unreadable file
// must not silently become one. Only the key list is locked on failure.
fn load_key_record(root: &Path) -> Option<String> {
    match storage::read_raw(&root.join(KEYS_FILE)).ok()? {
        None => Some(String::new()),
        Some(bytes) => String::from_utf8(bytes).ok().filter(|s| valid_keys(s)),
    }
}

/// "name (copy)", then "name (copy 2)"…, never colliding with a row of the same folder.
fn copy_name(base: &str, used: &HashSet<String>) -> Result<String> {
    let mut candidate = format!("{base} (copy)");
    let mut index = 2;
    while used.contains(&candidate) {
        candidate = format!("{base} (copy {index})");
        index += 1;
    }
    check_name(&candidate, 1024)?;
    Ok(candidate)
}

/// Copy one row as a new connection in `folder`, leaving `used` with the new name
/// claimed so a batch copy never creates two rows with the same folder and name.
fn copy_row(source: &Profile, folder: &str, used: &mut HashSet<String>) -> Result<Profile> {
    let id = new_id();
    let mut fields = source.fields.clone();
    fields.folder = folder.to_owned();
    fields.name = copy_name(&fields.name, used)?;
    used.insert(fields.name.clone());
    let password = match &source.password {
        Some(credential) => Some(
            credential.copy_for(
                &source
                    .fields
                    .password_binding(&source.id, source.gateway.as_deref()),
                &fields.password_binding(&id, source.gateway.as_deref()),
            )?,
        ),
        None => None,
    };
    Ok(Profile {
        favorite: false,
        gateway: source.gateway.clone(),
        id,
        fields,
        password,
    })
}

fn free_folder_name(
    known: &std::collections::BTreeSet<&str>,
    parent: &str,
    base: &str,
) -> Result<String> {
    let mut candidate = format!("{base} (copy)");
    let mut index = 2;
    while known.contains(join_folder(parent, &candidate).as_str()) {
        candidate = format!("{base} (copy {index})");
        index += 1;
    }
    check_name(&candidate, 1024)?;
    Ok(join_folder(parent, &candidate))
}

fn replace_prefix(path: &str, from: &str, to: &str) -> String {
    format!("{to}{}", &path[from.len()..])
}
