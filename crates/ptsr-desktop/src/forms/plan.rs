//! Pure profile-form logic: per-protocol field sets, port autofill, group edit
//! and tag normalization.
//!
//! The module is independent of egui, performs no I/O and never touches the
//! network. Everything is passed by value: `apply_group` reads a slice of drafts
//! and returns a new vector, the input slice is never mutated.

use crate::app::tags::{MAX_TAG_LEN, MAX_TAGS};
use ptsr_model::{GatewayRef, ProfileDraft, Protocol};

/// One field of the profile form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FormField {
    Name,
    Folder,
    Host,
    Port,
    Username,
    /// The SSH jump host picker: only the SSH form offers it.
    SshGateway,
    /// The RDP gateway picker on the RDP page.
    Gateway,
    Resolution,
    RdpOptions,
    Tags,
}

/// Description of a single form field: which one and whether it is required.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FieldSpec {
    pub field: FormField,
    pub required: bool,
}

const NAME: FieldSpec = FieldSpec {
    field: FormField::Name,
    required: true,
};
const FOLDER: FieldSpec = FieldSpec {
    field: FormField::Folder,
    required: false,
};
const HOST: FieldSpec = FieldSpec {
    field: FormField::Host,
    required: true,
};
const PORT: FieldSpec = FieldSpec {
    field: FormField::Port,
    required: true,
};
const USERNAME: FieldSpec = FieldSpec {
    field: FormField::Username,
    required: true,
};
const SSH_GATEWAY: FieldSpec = FieldSpec {
    field: FormField::SshGateway,
    required: false,
};
const GATEWAY: FieldSpec = FieldSpec {
    field: FormField::Gateway,
    required: false,
};
const RESOLUTION: FieldSpec = FieldSpec {
    field: FormField::Resolution,
    required: false,
};
const RDP_OPTIONS: FieldSpec = FieldSpec {
    field: FormField::RdpOptions,
    required: false,
};
const TAGS: FieldSpec = FieldSpec {
    field: FormField::Tags,
    required: false,
};

/// SSH: credentials are required, the jump host is optional, no RDP-only fields.
const SSH_FIELDS: &[FieldSpec] = &[NAME, FOLDER, HOST, PORT, USERNAME, SSH_GATEWAY, TAGS];

/// Telnet: the transport takes no credentials, so `Username` is not offered.
const TELNET_FIELDS: &[FieldSpec] = &[NAME, FOLDER, HOST, PORT, TAGS];

/// RDP: the full set, including gateway, resolution and RDP options.
const RDP_FIELDS: &[FieldSpec] = &[
    NAME,
    FOLDER,
    HOST,
    PORT,
    USERNAME,
    GATEWAY,
    RESOLUTION,
    RDP_OPTIONS,
    TAGS,
];

const ALL_PROTOCOLS: [Protocol; 3] = [Protocol::Ssh, Protocol::Telnet, Protocol::Rdp];

/// The form field set for a protocol.
pub(crate) fn fields(protocol: Protocol) -> &'static [FieldSpec] {
    match protocol {
        Protocol::Ssh => SSH_FIELDS,
        Protocol::Telnet => TELNET_FIELDS,
        Protocol::Rdp => RDP_FIELDS,
    }
}

/// `true` when the form for `protocol` offers `field`.
pub(crate) fn shows(protocol: Protocol, field: FormField) -> bool {
    fields(protocol).iter().any(|spec| spec.field == field)
}

/// `true` when `port` is the default port of another protocol.
fn is_foreign_default(port: u16, protocol: Protocol) -> bool {
    ALL_PROTOCOLS
        .iter()
        .any(|other| *other != protocol && other.default_port() == port)
}

/// The port to show after a protocol switch: a user-chosen port stays, an empty
/// field or another protocol's default is replaced by this protocol's default.
pub(crate) fn autofill_port(current: Option<u16>, protocol: Protocol) -> u16 {
    match current {
        Some(port) if port != 0 && !is_foreign_default(port, protocol) => port,
        _ => protocol.default_port(),
    }
}

/// Tag normalization: trim, drop empties, lower-case, strip a leading `#`,
/// truncate to `MAX_TAG_LEN` chars on a char boundary, de-duplicate keeping the
/// first occurrence and cap at `MAX_TAGS`.
///
/// A token consisting only of `#` is empty after the strip and is dropped.
pub(crate) fn normalize_tags(tags: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(tags.len().min(MAX_TAGS));
    for raw in tags {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
            continue;
        }
        let lowered = trimmed.to_lowercase();
        let without_hash = lowered.trim_start_matches(|c: char| c == '#' || c.is_whitespace());
        if without_hash.is_empty() {
            continue;
        }
        let tag: String = without_hash.chars().take(MAX_TAG_LEN).collect();
        let tag = tag.trim_end();
        if tag.is_empty() || out.iter().any(|existing| existing == tag) {
            continue;
        }
        out.push(tag.to_string());
        if out.len() == MAX_TAGS {
            break;
        }
    }
    out
}

/// A batch edit applied to several profile drafts at once.
///
/// The group-edit dialog is the next step; the logic and its tests land first.
///
/// `folder = Some("")` (or whitespace only) means "keep as is".
/// `gateway = None` means "don't touch"; this patch cannot clear a gateway.
#[derive(Clone, Debug, Default)]
pub(crate) struct GroupPatch {
    pub folder: Option<String>,
    pub tags_add: Vec<String>,
    pub port: Option<u16>,
    pub gateway: Option<Box<GatewayRef>>,
}

/// Group-edit failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GroupEditError {
    /// The draft list is empty.
    Empty,
    /// A `tags_add` entry that normalizes to an empty tag.
    InvalidTag,
    /// The port field is not a number in 1..=65535.
    InvalidPort,
    InvalidFolder,
    TextSharingActive,
    ConsentRequired,
}

/// Validates added tags before anything is applied: each entry must normalize
/// to a non-empty tag. Returns the normalized tags.
fn validate_tags_add(tags_add: &[String]) -> Result<Vec<String>, GroupEditError> {
    let mut normalized = Vec::with_capacity(tags_add.len());
    for raw in tags_add {
        let one = normalize_tags(std::slice::from_ref(raw));
        let Some(tag) = one.into_iter().next() else {
            return Err(GroupEditError::InvalidTag);
        };
        normalized.push(tag);
    }
    Ok(normalized)
}

/// Applies `patch` to every draft atomically: validation first, then a new
/// vector is built. On error nothing changes — and in any case the input slice
/// is never mutated, so no draft is half-written.
pub(crate) fn apply_group(
    drafts: &[ProfileDraft],
    patch: &GroupPatch,
) -> Result<Vec<ProfileDraft>, GroupEditError> {
    if drafts.is_empty() {
        return Err(GroupEditError::Empty);
    }

    let added = validate_tags_add(&patch.tags_add)?;

    let folder = patch
        .folder
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);

    let mut out = Vec::with_capacity(drafts.len());
    for draft in drafts {
        let mut next = draft.clone();

        if let Some(value) = folder.as_deref() {
            next.folder = value.to_owned();
        }
        if let Some(port) = patch.port {
            next.port = port;
        }
        if let Some(gateway) = patch.gateway.as_deref() {
            next.gateway = Some(Box::new(gateway.clone()));
        }
        if next.protocol == Protocol::Rdp
            && next.rdp_options.clipboard.advertised()
            && (draft.port != next.port || draft.gateway != next.gateway)
        {
            return Err(GroupEditError::TextSharingActive);
        }
        if !added.is_empty() {
            let mut merged = Vec::with_capacity(next.tags.len() + added.len());
            merged.extend(next.tags.iter().cloned());
            merged.extend(added.iter().cloned());
            next.tags = normalize_tags(&merged);
        }

        out.push(next);
    }

    Ok(out)
}

/// Builds a new profile draft from an existing profile (`template`).
///
/// The template supplies the *settings*, not the destination: `id` is cleared
/// (the store assigns a fresh one) and `name`/`host` start empty. `ProfileMeta`
/// carries no secret — only the `has_password` flag — so nothing secret-shaped
/// can be copied either.
///
/// Copied verbatim: `folder`, `protocol`, `port`, `tags` (normalized once, on
/// save, never again here) and `icon`.
///
/// Only the fields the form of that protocol actually shows are inherited:
/// * SSH — `username`, `gateway`;
/// * RDP — `username`, `gateway`, `resolution`, `rdp_options` except clipboard consent;
/// * Telnet — nothing extra: the form shows no username, gateway, resolution or
///   RDP options, so hidden values must not leak into the new profile.
///
/// Nothing is validated and no error is returned: empty required fields are the
/// form validator's job.
pub(crate) fn prefill_from(template: &ptsr_model::ProfileMeta) -> ProfileDraft {
    let mut draft = ProfileDraft {
        icon: template.icon,
        resolution: Default::default(),
        rdp_options: Default::default(),
        gateway: None,
        tags: template.tags.clone(),
        id: None,
        name: String::new(),
        folder: template.folder.clone(),
        protocol: template.protocol,
        host: String::new(),
        port: template.port,
        username: String::new(),
    };

    match template.protocol {
        Protocol::Ssh => {
            draft.username = template.username.clone();
            draft.gateway = template.gateway.clone();
        }
        Protocol::Rdp => {
            draft.username = template.username.clone();
            draft.gateway = template.gateway.clone();
            draft.resolution = template.resolution;
            draft.rdp_options = template.rdp_options;
            // Sharing text with a new destination requires its own consent.
            draft.rdp_options.clipboard = Default::default();
        }
        // Telnet: the defaults set above are kept on purpose.
        Protocol::Telnet => {}
    }

    draft
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(name: &str, protocol: Protocol, port: u16) -> ProfileDraft {
        ProfileDraft {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            gateway: None,
            tags: Vec::new(),
            id: None,
            name: name.to_string(),
            folder: String::new(),
            protocol,
            host: "fixture.invalid".to_string(),
            port,
            username: "fixture".to_string(),
        }
    }

    #[test]
    fn telnet_hides_credentials_and_only_rdp_offers_display_fields() {
        // Telnet carries no credentials at all.
        assert!(!shows(Protocol::Telnet, FormField::Username));
        assert!(!shows(Protocol::Telnet, FormField::SshGateway));
        // SSH keeps the username and its own jump-host picker, never the RDP gateway.
        assert!(shows(Protocol::Ssh, FormField::Username));
        assert!(shows(Protocol::Ssh, FormField::SshGateway));
        assert!(!shows(Protocol::Ssh, FormField::Gateway));
        // RDP has the gateway page fields and nothing SSH-specific.
        assert!(shows(Protocol::Rdp, FormField::Gateway));
        assert!(shows(Protocol::Rdp, FormField::Resolution));
        assert!(!shows(Protocol::Rdp, FormField::SshGateway));
        assert!(!shows(Protocol::Telnet, FormField::Resolution));
        // Required: name, host and port everywhere; credentials only where they are used.
        for (protocol, required) in [
            (
                Protocol::Ssh,
                vec![
                    FormField::Name,
                    FormField::Host,
                    FormField::Port,
                    FormField::Username,
                ],
            ),
            (
                Protocol::Telnet,
                vec![FormField::Name, FormField::Host, FormField::Port],
            ),
            (
                Protocol::Rdp,
                vec![
                    FormField::Name,
                    FormField::Host,
                    FormField::Port,
                    FormField::Username,
                ],
            ),
        ] {
            let seen: Vec<FormField> = fields(protocol)
                .iter()
                .filter(|spec| spec.required)
                .map(|spec| spec.field)
                .collect();
            assert_eq!(seen, required, "{protocol:?}");
        }
    }

    #[test]
    fn protocol_switch_keeps_a_typed_port_and_replaces_an_empty_one() {
        assert_eq!(autofill_port(Some(2222), Protocol::Rdp), 2222);
        assert_eq!(autofill_port(Some(2022), Protocol::Telnet), 2022);
        assert_eq!(autofill_port(None, Protocol::Rdp), 3389);
        assert_eq!(autofill_port(Some(0), Protocol::Ssh), 22);
        // Another protocol's default is treated as an auto-filled value.
        assert_eq!(autofill_port(Some(23), Protocol::Ssh), 22);
    }

    #[test]
    fn tags_are_lowercased_stripped_and_deduplicated() {
        let input = vec![
            "  База ".to_string(),
            "#Отчёт".to_string(),
            "база".to_string(),
            "#".to_string(),
            "  ".to_string(),
            "ок\u{7}".to_string(),
        ];
        assert_eq!(
            normalize_tags(&input),
            vec!["база".to_string(), "отчёт".to_string()]
        );
    }

    #[test]
    fn long_tags_are_truncated_to_the_stored_limit() {
        let tags = normalize_tags(&["#".to_string() + &"б".repeat(40)]);
        assert_eq!(tags.len(), 1);
        assert_eq!(tags[0].chars().count(), MAX_TAG_LEN);
        assert!(tags[0].chars().all(|c| c == 'б'));
    }

    #[test]
    fn repeated_hashes_and_trailing_space_do_not_survive_group_edit() {
        let patch = GroupPatch {
            tags_add: vec!["##Смена".to_string(), "# #Отчёт".to_string()],
            ..GroupPatch::default()
        };
        let out = apply_group(&[draft("a", Protocol::Ssh, 22)], &patch).expect("valid patch");
        assert_eq!(
            out[0].tags,
            vec!["смена".to_string(), "отчёт".to_string()],
            "повторный хеш и пробел после него не часть метки"
        );

        let truncated = "a".repeat(MAX_TAG_LEN - 1);
        let long = apply_group(
            &[draft("a", Protocol::Ssh, 22)],
            &GroupPatch {
                tags_add: vec![format!("{truncated} b")],
                ..GroupPatch::default()
            },
        )
        .expect("valid patch");
        assert_eq!(
            long[0].tags,
            vec![truncated],
            "обрезка не оставляет хвостовой пробел"
        );
    }

    #[test]
    fn group_edit_is_atomic_and_never_mutates_input() {
        let base = vec![
            draft("a", Protocol::Ssh, 22),
            draft("b", Protocol::Rdp, 3389),
        ];
        let patch = GroupPatch {
            folder: Some("  Лаб  ".to_string()),
            tags_add: vec!["#Смена".to_string()],
            port: Some(2200),
            gateway: None,
        };
        let out = apply_group(&base, &patch).expect("valid patch");
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].folder, "Лаб");
        assert_eq!(out[1].tags, vec!["смена".to_string()]);
        assert_eq!(out[1].port, 2200);
        assert!(out[1].gateway.is_none());
        // The source drafts keep their old values.
        assert_eq!(base[0].folder, "");
        assert_eq!(base[1].port, 3389);
        assert!(base[1].tags.is_empty());
    }

    #[test]
    fn group_edit_refuses_empty_input_and_empty_tags_without_partial_write() {
        assert_eq!(
            apply_group(&[], &GroupPatch::default()),
            Err(GroupEditError::Empty)
        );

        let base = vec![draft("a", Protocol::Ssh, 22)];
        let patch = GroupPatch {
            folder: Some("Лаб".to_string()),
            tags_add: vec!["ок".to_string(), "#".to_string()],
            port: Some(2200),
            gateway: None,
        };
        assert_eq!(apply_group(&base, &patch), Err(GroupEditError::InvalidTag));
        assert_eq!(base[0].folder, "");
        assert_eq!(base[0].port, 22);
        assert!(base[0].tags.is_empty());
    }

    fn gateway(host: &str) -> Box<GatewayRef> {
        Box::new(GatewayRef {
            via: None,
            id: format!("gw-{host}"),
            host: host.to_string(),
            port: 22,
            username: "fixture".to_string(),
        })
    }

    #[test]
    fn foreign_default_is_only_replaced_on_the_matching_form() {
        // 3389 is the RDP default, so on the SSH form it reads as auto-filled.
        assert_eq!(autofill_port(Some(3389), Protocol::Ssh), 22);
        // 22 is SSH's own default and stays a user value.
        assert_eq!(autofill_port(Some(22), Protocol::Ssh), 22);
        // The same number is a plain user value on the RDP form.
        assert_eq!(autofill_port(Some(3389), Protocol::Rdp), 3389);
    }

    #[test]
    fn normalize_tags_caps_at_max_tags_keeping_the_first_sixteen_in_order() {
        let input: Vec<String> = (0..17).map(|index| format!("tag{index:02}")).collect();
        let out = normalize_tags(&input);
        assert_eq!(out.len(), MAX_TAGS);
        assert_eq!(out, input[..MAX_TAGS]);
        assert!(
            !out.iter().any(|tag| tag == "tag16"),
            "the seventeenth tag must not fit"
        );
    }

    #[test]
    fn deduplication_is_case_insensitive_after_stripping_the_hash() {
        let input = vec!["#База".to_string(), "база".to_string(), "БАЗА".to_string()];
        assert_eq!(normalize_tags(&input), vec!["база".to_string()]);
    }

    #[test]
    fn group_edit_gives_every_draft_its_own_gateway_clone() {
        let mut with_gateway = draft("a", Protocol::Rdp, 3389);
        with_gateway.gateway = Some(gateway("old.invalid"));
        let base = vec![with_gateway, draft("b", Protocol::Rdp, 3389)];
        let patch = GroupPatch {
            gateway: Some(gateway("new.invalid")),
            ..GroupPatch::default()
        };
        let out = apply_group(&base, &patch).expect("gateway patch");
        for (index, next) in out.iter().enumerate() {
            let applied = next.gateway.as_deref().expect("gateway applied");
            assert_eq!(applied.host, "new.invalid", "draft {index}");
            let applied_ptr = applied as *const GatewayRef;
            let patch_ptr = patch.gateway.as_deref().expect("patch gateway") as *const GatewayRef;
            assert!(
                !std::ptr::eq(applied_ptr, patch_ptr),
                "draft {index} shares the patch Box"
            );
            if let Some(other) = out.get(index + 1).and_then(|next| next.gateway.as_deref()) {
                assert!(
                    !std::ptr::eq(applied_ptr, other as *const GatewayRef),
                    "drafts {index} and {} share a Box",
                    index + 1
                );
            }
        }
        // The old Box is not reused and the input is untouched.
        assert_eq!(
            base[0].gateway.as_deref().expect("old gateway").host,
            "old.invalid"
        );
        assert!(base[1].gateway.is_none());
    }

    #[test]
    fn group_edit_keeps_existing_tags_first_and_caps_the_merged_list() {
        let mut first = draft("a", Protocol::Ssh, 22);
        first.tags = vec!["старый".to_string(), "#Отчёт".to_string()];
        let mut second = draft("b", Protocol::Ssh, 22);
        second.tags = vec!["база".to_string()];
        let base = vec![first, second];
        let patch = GroupPatch {
            tags_add: vec!["#Смена".to_string(), "новый".to_string()],
            ..GroupPatch::default()
        };
        let out = apply_group(&base, &patch).expect("tag patch");
        assert_eq!(out[0].tags, vec!["старый", "отчёт", "смена", "новый"]);
        assert_eq!(out[1].tags, vec!["база", "смена", "новый"]);

        // 16 existing tags leave no room: the merged list keeps the first MAX_TAGS.
        let mut crowded = draft("c", Protocol::Ssh, 22);
        crowded.tags = (0..16).map(|index| format!("tag{index:02}")).collect();
        let crowded_patch = GroupPatch {
            tags_add: (0..4).map(|index| format!("add{index:02}")).collect(),
            ..GroupPatch::default()
        };
        let crowded_out = apply_group(&[crowded], &crowded_patch).expect("crowded patch");
        let expected: Vec<String> = (0..MAX_TAGS)
            .map(|index| format!("tag{index:02}"))
            .collect();
        assert_eq!(crowded_out[0].tags, expected);

        // Source drafts keep their original text, including the hash.
        assert_eq!(
            base[0].tags,
            vec!["старый".to_string(), "#Отчёт".to_string()]
        );
        assert_eq!(base[1].tags, vec!["база".to_string()]);
    }

    #[test]
    fn blank_folder_and_empty_patch_keep_every_field() {
        let base = vec![draft("a", Protocol::Ssh, 2222)];
        for folder in [None, Some(String::new()), Some("   ".to_string())] {
            let out = apply_group(
                &base,
                &GroupPatch {
                    folder,
                    ..GroupPatch::default()
                },
            )
            .expect("no-op patch");
            assert_eq!(out[0], base[0]);
        }
    }
}

#[cfg(test)]
mod prefill_tests {
    use super::prefill_from;
    use ptsr_model::rdp::{Depth, Options, Resolution};
    use ptsr_model::{GatewayRef, ProfileMeta, Protocol};

    fn gateway() -> Box<GatewayRef> {
        Box::new(GatewayRef {
            via: None,
            id: "jump-profile".to_string(),
            host: "jump.invalid".to_string(),
            port: 2222,
            username: "jump-user".to_string(),
        })
    }

    /// A non-default RDP look, so "hidden values do not leak" is a real check
    /// and not a comparison of two `Default::default()` values.
    fn rdp_options() -> Options {
        Options {
            strict_name: true,
            wallpaper: false,
            depth: Depth::Bpp16,
            ..Options::default()
        }
    }

    /// The tags are deliberately not normalized (mixed case, padding, a hash):
    /// `prefill_from` must copy them as is, normalization happens on save.
    fn template(protocol: Protocol) -> ProfileMeta {
        ProfileMeta {
            icon: None,
            resolution: Resolution::FullHd,
            rdp_options: rdp_options(),
            gateway: None,
            tags: vec!["Ops".to_string(), " #Prod ".to_string()],
            id: "profile-1".to_string(),
            name: "Template".to_string(),
            folder: "servers".to_string(),
            protocol,
            host: "old.invalid".to_string(),
            port: 2222,
            username: "template-user".to_string(),
            has_password: true,
        }
    }

    #[test]
    fn ssh_template_keeps_settings_and_clears_the_destination() {
        let mut meta = template(Protocol::Ssh);
        meta.gateway = Some(gateway());

        let draft = prefill_from(&meta);

        assert_eq!(draft.id, None);
        assert_eq!(draft.name, "");
        assert_eq!(draft.host, "");
        assert_eq!(draft.folder, "servers");
        assert_eq!(draft.protocol, Protocol::Ssh);
        assert_eq!(draft.port, 2222);
        assert_eq!(draft.tags, vec!["Ops".to_string(), " #Prod ".to_string()]);
        assert_eq!(draft.icon, None);
        assert_eq!(draft.username, "template-user");
        assert_eq!(draft.gateway, Some(gateway()));
        // The SSH form has no RDP fields, so they stay at their defaults even
        // though the template carries non-default ones.
        assert_eq!(draft.resolution, Resolution::default());
        assert_eq!(draft.rdp_options, Options::default());
    }

    #[test]
    fn telnet_template_drops_every_hidden_field() {
        let mut meta = template(Protocol::Telnet);
        meta.port = 23;
        meta.gateway = Some(gateway());

        let draft = prefill_from(&meta);

        assert_eq!(draft.username, "");
        assert_eq!(draft.gateway, None);
        assert_eq!(draft.resolution, Resolution::default());
        assert_eq!(draft.rdp_options, Options::default());
        assert_eq!(draft.port, 23);
        assert_eq!(draft.tags, vec!["Ops".to_string(), " #Prod ".to_string()]);
        assert_eq!(draft.protocol, Protocol::Telnet);
    }

    #[test]
    fn rdp_template_keeps_gateway_resolution_and_options() {
        let mut meta = template(Protocol::Rdp);
        meta.gateway = Some(gateway());

        let draft = prefill_from(&meta);

        assert_eq!(draft.id, None);
        assert_eq!(draft.name, "");
        assert_eq!(draft.host, "");
        assert_eq!(draft.username, "template-user");
        assert_eq!(draft.gateway, Some(gateway()));
        assert_eq!(draft.resolution, Resolution::FullHd);
        assert_eq!(draft.rdp_options, rdp_options());
        // Non-default values really travelled, so the check above is not vacuous.
        assert_ne!(draft.resolution, Resolution::default());
        assert_ne!(draft.rdp_options, Options::default());
    }

    #[test]
    fn rdp_template_requires_fresh_consent_for_text_sharing() {
        use ptsr_model::rdp::clipboard::Policy;

        let mut meta = template(Protocol::Rdp);
        for (to_remote, to_local) in [(true, true), (true, false), (false, true)] {
            let original = Policy {
                to_remote,
                to_local,
            };
            meta.rdp_options.clipboard = original;
            let draft = prefill_from(&meta);
            assert!(!draft.rdp_options.clipboard.to_remote);
            assert!(!draft.rdp_options.clipboard.to_local);
            assert_eq!(draft.rdp_options, rdp_options());
            assert_eq!(meta.rdp_options.clipboard, original);
        }
    }

    #[test]
    fn prefill_is_deterministic_and_leaves_the_template_untouched() {
        let mut meta = template(Protocol::Rdp);
        meta.gateway = Some(gateway());
        let before = meta.clone();

        let first = prefill_from(&meta);
        let second = prefill_from(&meta);

        assert_eq!(first, second);
        assert_eq!(meta, before);
    }
}
