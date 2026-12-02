use super::*;
use portico_model::manual_macro::{MAX_STEPS, MacroMeta, step_count};
use serde::{Deserialize, Serialize};
const FILE: &str = "macros-v1.json";
const MAX_ENTRIES: usize = 128;
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Row {
    meta: MacroMeta,
    body: Credential,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Book {
    version: u8,
    items: Vec<Row>,
}
fn binding(meta: &MacroMeta) -> Vec<u8> {
    serde_json::to_vec(&("portico.manual-macro.v1", &meta.id, &meta.name, meta.steps))
        .expect("primitive tuple")
}
pub(super) struct Shelf {
    book: Book,
    raw: Option<Vec<u8>>,
}
impl Shelf {
    pub(super) fn open(root: &Path) -> Result<Self> {
        let raw = storage::read_raw(&root.join(FILE))?;
        let book: Book = storage::decode(&raw)?.unwrap_or_else(|| Book {
            version: 1,
            items: Vec::new(),
        });
        if book.version != 1 || book.items.len() > MAX_ENTRIES {
            return Err(Error::InvalidStore);
        }
        let mut ids = HashSet::new();
        let mut names = HashSet::new();
        for row in &book.items {
            let m = &row.meta;
            check_id(&m.id)?;
            check_name(&m.name, 160)?;
            if !(1..=MAX_STEPS).contains(&m.steps)
                || !ids.insert(&m.id)
                || !names.insert(m.name.to_lowercase())
            {
                return Err(Error::InvalidStore);
            }
            row.body.verify(&binding(m))?;
        }
        Ok(Self { book, raw })
    }
    pub(super) fn metadata(&self) -> Vec<MacroMeta> {
        self.book.items.iter().map(|r| r.meta.clone()).collect()
    }
    fn unchanged(&self, root: &Path) -> Result<()> {
        if storage::read_raw(&root.join(FILE))? != self.raw {
            return Err(Error::ChangedOnDisk);
        }
        Ok(())
    }
    fn commit(&mut self, root: &Path, next: Book) -> Result<()> {
        self.unchanged(root)?;
        self.raw = Some(storage::replace(root, FILE, &next, self.raw.is_some())?);
        self.book = next;
        Ok(())
    }
}
impl Store {
    pub fn save_macro(&mut self, name: String, body: SecretText) -> Result<MacroMeta> {
        self.shelf.unchanged(&self.root)?;
        let name = name.trim().to_owned();
        check_name(&name, 160)?;
        let steps = step_count(body.expose()).ok_or(Error::InvalidInput("macro steps"))?;
        if self.shelf.book.items.len() >= MAX_ENTRIES {
            return Err(Error::Limit);
        }
        if self
            .shelf
            .book
            .items
            .iter()
            .any(|r| r.meta.name.to_lowercase() == name.to_lowercase())
        {
            return Err(Error::DuplicateName);
        }
        let m = MacroMeta {
            id: new_id(),
            name,
            steps,
        };
        let sealed = Credential::seal(body.expose(), &binding(&m))?;
        let mut book = self.shelf.book.clone();
        book.items.push(Row {
            meta: m.clone(),
            body: sealed,
        });
        self.shelf.commit(&self.root, book)?;
        Ok(m)
    }
    pub fn remove_macro(&mut self, id: &str) -> Result<()> {
        check_id(id)?;
        let mut book = self.shelf.book.clone();
        let i = book
            .items
            .iter()
            .position(|r| r.meta.id == id)
            .ok_or(Error::NotFound)?;
        book.items.remove(i);
        self.shelf.commit(&self.root, book)
    }
    /// Transport-only access: validate the exact protected identity and body before the explicit operation.
    pub fn use_macro<T>(&self, id: &str, send: impl FnOnce(&str) -> T) -> Result<T> {
        check_id(id)?;
        self.shelf.unchanged(&self.root)?;
        let row = self
            .shelf
            .book
            .items
            .iter()
            .find(|r| r.meta.id == id)
            .ok_or(Error::NotFound)?;
        row.body.use_for(&binding(&row.meta), |s| {
            if step_count(s) != Some(row.meta.steps) {
                return Err(Error::InvalidStore);
            }
            Ok(send(s))
        })?
    }
}
