use serde::{Deserialize, Serialize};
/// The snapshot, export dialogs and accessibility tree never receive a stored macro body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MacroMeta {
    pub id: String,
    pub name: String,
    pub steps: usize,
}
pub const MAX_STEPS: usize = 32;
pub const MAX_BODY: usize = 16 * 1024;
pub fn valid_step(s: &str) -> bool {
    !s.trim().is_empty() && s.len()<=2048 && !s.chars().any(|c|c.is_control()||matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
}
pub fn step_count(s: &str) -> Option<usize> {
    if s.is_empty() || s.len() > MAX_BODY {
        return None;
    }
    let n = s.split('\n').count();
    (n <= MAX_STEPS && s.split('\n').all(valid_step)).then_some(n)
}
