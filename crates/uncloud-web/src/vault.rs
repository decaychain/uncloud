//! Password-vault logic on top of `keepass`, free of UI and browser APIs so it
//! can be unit tested natively.

use keepass::config::{DatabaseConfig, DatabaseVersion, InnerCipherConfig, KdfConfig};
use keepass::db::{
    fields, DatabaseOpenError, Entry, EntryId, GroupId, GroupRef, Icon, Times, Value,
};
use keepass::error::DatabaseKeyError;
use keepass::{Database, DatabaseKey};
use sha2::{Digest, Sha256};
use totp_rs::{Algorithm, Secret, TOTP};

const RECYCLE_BIN_NAME: &str = "Recycle Bin";
const RECYCLE_BIN_ICON: usize = 43;

// ── Open and save ─────────────────────────────────────────────────────────

pub struct OpenedDatabase {
    pub db: Database,
    /// Set when the file uses an older format that saving converts.
    pub converted_from: Option<String>,
}

pub fn open(bytes: &[u8], password: &str) -> Result<OpenedDatabase, String> {
    let key = DatabaseKey::new().with_password(password);
    let mut db = Database::parse(bytes, key).map_err(|e| open_error_message(&e))?;

    // Only KDBX 4.1 can be written.
    let converted_from = match db.config.version {
        DatabaseVersion::KDB4(_) => None,
        DatabaseVersion::KDB3(_) => {
            // KDBX 4 programs expect ChaCha20 for the protected fields.
            db.config.inner_cipher_config = InnerCipherConfig::ChaCha20;
            Some("KDBX 3".to_string())
        }
        _ => {
            return Err(
                "This is a KeePass 1 database. Convert it to the .kdbx format first.".to_string(),
            )
        }
    };
    db.config.version = DatabaseConfig::default().version;
    Ok(OpenedDatabase { db, converted_from })
}

pub fn encrypt(db: &Database, password: &str) -> Result<Vec<u8>, String> {
    let mut buffer = Vec::new();
    db.save(&mut buffer, DatabaseKey::new().with_password(password))
        .map_err(|e| format!("Could not encrypt the vault: {e}"))?;
    Ok(buffer)
}

pub fn new_database(name: &str) -> Database {
    let mut config = DatabaseConfig::default();
    // The library default uses 1 MiB, which offers little resistance to
    // guessing on graphics cards.
    config.kdf_config = KdfConfig::Argon2id {
        iterations: 3,
        memory: 64 * 1024 * 1024,
        parallelism: 4,
        version: argon2::Version::Version13,
    };
    let mut db = Database::with_config(config);
    let name = name
        .strip_suffix(".kdbx")
        .unwrap_or(name)
        .trim()
        .to_string();
    db.meta.database_name = Some(name.clone());
    db.root_mut().name = name;
    db
}

fn open_error_message(error: &DatabaseOpenError) -> String {
    match error {
        DatabaseOpenError::Key(DatabaseKeyError::IncorrectKey) => {
            "Wrong master password. Vaults that also need a key file cannot be opened here."
                .to_string()
        }
        other => format!("This file could not be read as a vault: {other}"),
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn is_vault_file(name: &str) -> bool {
    name.len() > 5 && name.to_ascii_lowercase().ends_with(".kdbx")
}

// ── Browsing ──────────────────────────────────────────────────────────────

#[derive(Clone, PartialEq)]
pub struct EntryView {
    pub id: EntryId,
    pub title: String,
    pub username: String,
    pub url: String,
    pub has_totp: bool,
}

#[derive(Clone, PartialEq)]
pub struct GroupView {
    pub id: GroupId,
    pub name: String,
    pub depth: usize,
    pub entry_count: usize,
    pub is_recycle_bin: bool,
}

#[derive(Clone, PartialEq)]
pub enum EntryFilter {
    All,
    Group(GroupId),
    Search(String),
}

fn entry_view(entry: &Entry) -> EntryView {
    EntryView {
        id: entry.id(),
        title: entry
            .get_title()
            .filter(|title| !title.is_empty())
            .unwrap_or("Untitled")
            .to_string(),
        username: entry.get_username().unwrap_or("").to_string(),
        url: entry.get_url().unwrap_or("").to_string(),
        has_totp: has_totp(entry),
    }
}

fn recycle_bin_id(db: &Database) -> Option<GroupId> {
    db.recycle_bin().map(|group| group.id())
}

fn count_entries(group: &GroupRef<'_>) -> usize {
    group.entries().count() + group.groups().map(|g| count_entries(&g)).sum::<usize>()
}

pub fn groups(db: &Database) -> Vec<GroupView> {
    fn collect(
        group: &GroupRef<'_>,
        depth: usize,
        bin: Option<GroupId>,
        out: &mut Vec<GroupView>,
    ) {
        out.push(GroupView {
            id: group.id(),
            name: group.name.clone(),
            depth,
            entry_count: count_entries(group),
            is_recycle_bin: bin == Some(group.id()),
        });
        for child in group.groups() {
            collect(&child, depth + 1, bin, out);
        }
    }
    let mut out = Vec::new();
    collect(&db.root(), 0, recycle_bin_id(db), &mut out);
    out
}

/// Entries matching the filter. Deleted entries show only when the recycle bin
/// itself (or a group inside it) is selected.
pub fn entries(db: &Database, filter: &EntryFilter) -> Vec<EntryView> {
    fn collect(group: &GroupRef<'_>, skip: Option<GroupId>, out: &mut Vec<EntryView>) {
        out.extend(group.entries().map(|entry| entry_view(&entry)));
        for child in group.groups() {
            if skip != Some(child.id()) {
                collect(&child, skip, out);
            }
        }
    }

    let bin = recycle_bin_id(db);
    let mut out = Vec::new();
    match filter {
        EntryFilter::Group(id) => {
            if let Some(group) = db.group(*id) {
                collect(&group, None, &mut out);
            }
        }
        EntryFilter::All => collect(&db.root(), bin, &mut out),
        EntryFilter::Search(query) => {
            let query = query.trim().to_lowercase();
            collect(&db.root(), bin, &mut out);
            out.retain(|entry| {
                [&entry.title, &entry.username, &entry.url]
                    .iter()
                    .any(|value| value.to_lowercase().contains(&query))
            });
        }
    }
    out
}

/// Whether the entry sits in the recycle bin, at any depth.
pub fn is_recycled(db: &Database, id: EntryId) -> bool {
    db.entry(id)
        .is_some_and(|entry| is_group_recycled(db, entry.parent().id()))
}

/// Whether the group is the recycle bin or inside it.
pub fn is_group_recycled(db: &Database, id: GroupId) -> bool {
    let Some(bin) = recycle_bin_id(db) else {
        return false;
    };
    let mut group = Some(id);
    while let Some(current) = group {
        if current == bin {
            return true;
        }
        group = db
            .group(current)
            .and_then(|g| g.parent().map(|parent| parent.id()));
    }
    false
}

/// The address to open for an entry's URL field, or `None` when it is not a
/// web address (so it must not become a link).
pub fn link_target(url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() || url.contains(char::is_whitespace) {
        return None;
    }
    if let Some((scheme, rest)) = url.split_once("://") {
        let allowed = ["http", "https", "ftp"]
            .iter()
            .any(|s| scheme.eq_ignore_ascii_case(s));
        return (allowed && !rest.is_empty()).then(|| url.to_string());
    }
    let host = url
        .split(['/', ':', '?', '#'])
        .next()
        .unwrap_or_default();
    (host.contains('.') || host.eq_ignore_ascii_case("localhost"))
        .then(|| format!("https://{url}"))
}

// ── Editing ───────────────────────────────────────────────────────────────

#[derive(Clone, Default, PartialEq)]
pub struct CustomField {
    pub name: String,
    pub value: String,
    pub protected: bool,
}

#[derive(Clone, Default, PartialEq)]
pub struct EntryForm {
    pub title: String,
    pub username: String,
    pub password: String,
    pub totp: String,
    pub url: String,
    pub notes: String,
    pub custom: Vec<CustomField>,
    pub group: Option<GroupId>,
}

fn is_standard_field(name: &str) -> bool {
    fields::KNOWN_FIELDS
        .iter()
        .any(|known| known.eq_ignore_ascii_case(name))
}

/// Fields shown to the user as custom ones, in a stable order.
pub fn custom_fields(entry: &Entry) -> Vec<CustomField> {
    let mut out: Vec<CustomField> = entry
        .fields
        .iter()
        .filter(|(name, _)| {
            !fields::KNOWN_FIELDS.contains(&name.as_str()) && !is_totp_field(name)
        })
        .map(|(name, value)| CustomField {
            name: name.clone(),
            value: value.get().clone(),
            protected: value.is_protected(),
        })
        .collect();
    out.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

impl EntryForm {
    pub fn from_entry(db: &Database, id: EntryId) -> Option<Self> {
        let entry = db.entry(id)?;
        let text = |name: &str| entry.get(name).unwrap_or("").to_string();
        Some(Self {
            title: text(fields::TITLE),
            username: text(fields::USERNAME),
            password: text(fields::PASSWORD),
            totp: totp_input(&entry).unwrap_or_default(),
            url: text(fields::URL),
            notes: text(fields::NOTES),
            custom: custom_fields(&entry),
            group: Some(entry.parent().id()),
        })
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.title.trim().is_empty() {
            return Err("Enter a title.".to_string());
        }
        let mut seen: Vec<&str> = Vec::new();
        for field in &self.custom {
            let name = field.name.trim();
            if name.is_empty() {
                if field.value.is_empty() {
                    continue;
                }
                return Err("Give every custom field a name.".to_string());
            }
            if is_standard_field(name) || is_totp_field(name) {
                return Err(format!(
                    "\"{name}\" is a built-in field. Choose another name for the custom field."
                ));
            }
            if seen.contains(&name) {
                return Err(format!("There are two custom fields named \"{name}\"."));
            }
            seen.push(name);
        }
        Ok(())
    }

    /// A TOTP value that differs from `stored` has to work before it replaces it.
    fn validate_totp(&self, stored: Option<&str>) -> Result<(), String> {
        let totp = self.totp.trim();
        if totp.is_empty() || stored.map(str::trim) == Some(totp) {
            return Ok(());
        }
        let config = parse_totp_value(totp)?;
        generate_totp_code(&config, 0).map(|_| ())
    }

    fn write_fields(&self, db: &mut Database, id: EntryId, totp_changed: bool) {
        let protection = db.meta.memory_protection.clone().unwrap_or_default();
        let Some(mut entry) = db.entry_mut(id) else {
            return;
        };
        let title = self.title.trim();
        let username = self.username.trim();
        for (name, value, protect) in [
            (fields::TITLE, title, protection.protect_title),
            (fields::USERNAME, username, protection.protect_username),
            (
                fields::PASSWORD,
                self.password.as_str(),
                protection.protect_password,
            ),
            (fields::URL, self.url.trim(), protection.protect_url),
            (fields::NOTES, self.notes.as_str(), protection.protect_notes),
        ] {
            let protect = entry
                .fields
                .get(name)
                .map_or(protect, |current| current.is_protected());
            set_field(&mut entry, name, value, protect);
        }

        if totp_changed {
            entry.fields.retain(|name, _| !is_totp_field(name));
            if !self.totp.trim().is_empty() {
                let value = totp_storage_value(&self.totp, title, username);
                entry.set_protected(fields::OTP, value);
            }
        }

        entry.fields.retain(|name, _| {
            fields::KNOWN_FIELDS.contains(&name.as_str())
                || is_totp_field(name)
                || self.custom.iter().any(|field| field.name.trim() == name)
        });
        for field in &self.custom {
            let name = field.name.trim();
            if !name.is_empty() {
                set_field(&mut entry, name, &field.value, field.protected);
            }
        }
        entry.times.last_modification = Some(Times::now());
    }
}

fn set_field(entry: &mut Entry, name: &str, value: &str, protected: bool) {
    let value = if protected {
        Value::protected(value)
    } else {
        Value::unprotected(value)
    };
    entry.set(name, value);
}

pub fn create_entry(db: &mut Database, form: &EntryForm) -> Result<EntryId, String> {
    form.validate()?;
    form.validate_totp(None)?;
    let group = form
        .group
        .filter(|id| db.group(*id).is_some())
        .unwrap_or_else(|| db.root().id());
    let id = db
        .group_mut(group)
        .ok_or_else(|| "The group no longer exists.".to_string())?
        .add_entry()
        .id();
    form.write_fields(db, id, true);
    Ok(id)
}

/// Apply the form to an entry, keeping the previous state in its history.
/// Returns whether anything changed.
pub fn update_entry(db: &mut Database, id: EntryId, form: &EntryForm) -> Result<bool, String> {
    let current =
        EntryForm::from_entry(db, id).ok_or_else(|| "The entry no longer exists.".to_string())?;
    if current == *form {
        return Ok(false);
    }
    form.validate()?;
    form.validate_totp(Some(&current.totp))?;

    let content_changed = EntryForm {
        group: current.group,
        ..form.clone()
    } != current;
    if content_changed {
        if let Some(mut entry) = db.entry_mut(id) {
            entry.track_changes();
        }
        form.write_fields(db, id, current.totp.trim() != form.totp.trim());
    }
    if let Some(group) = form.group.filter(|group| Some(*group) != current.group) {
        move_entry(db, id, group)?;
    }
    Ok(true)
}

fn move_entry(db: &mut Database, id: EntryId, group: GroupId) -> Result<(), String> {
    let mut entry = db
        .entry_mut(id)
        .ok_or_else(|| "The entry no longer exists.".to_string())?;
    entry
        .move_to(group)
        .map_err(|_| "The group no longer exists.".to_string())?;
    entry.times.location_changed = Some(Times::now());
    Ok(())
}

pub fn create_group(db: &mut Database, parent: Option<GroupId>, name: &str) -> GroupId {
    let parent = parent
        .filter(|id| db.group(*id).is_some())
        .unwrap_or_else(|| db.root().id());
    let mut parent = db.group_mut(parent).expect("the parent was just looked up");
    let mut group = parent.add_group();
    group.name = name.trim().to_string();
    group.id()
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Deletion {
    Recycled,
    Permanent,
}

/// What deleting this entry does: KeePass moves entries to the recycle bin
/// unless the vault turns it off or the entry is in there already.
pub fn deletion_kind(db: &Database, id: EntryId) -> Deletion {
    if db.meta.recyclebin_enabled == Some(false) || is_recycled(db, id) {
        Deletion::Permanent
    } else {
        Deletion::Recycled
    }
}

pub fn delete_entry(db: &mut Database, id: EntryId) -> Result<Deletion, String> {
    let kind = deletion_kind(db, id);
    match kind {
        Deletion::Recycled => {
            let bin = match recycle_bin_id(db) {
                Some(bin) => bin,
                None => create_recycle_bin(db),
            };
            move_entry(db, id, bin)?;
        }
        Deletion::Permanent => {
            db.entry_mut(id)
                .ok_or_else(|| "The entry no longer exists.".to_string())?
                .remove();
            db.deleted_objects.insert(id.uuid(), Some(Times::now()));
        }
    }
    Ok(kind)
}

/// Move an entry out of the recycle bin, back to where it was if that group
/// still exists.
pub fn restore_entry(db: &mut Database, id: EntryId) -> Result<(), String> {
    let previous = db
        .entry(id)
        .and_then(|entry| entry.previous_parent().map(|group| group.id()))
        .filter(|group| !is_group_recycled(db, *group))
        .unwrap_or_else(|| db.root().id());
    move_entry(db, id, previous)
}

fn create_recycle_bin(db: &mut Database) -> GroupId {
    let id = {
        let mut root = db.root_mut();
        let mut bin = root.add_group();
        bin.name = RECYCLE_BIN_NAME.to_string();
        bin.set_icon_builtin(RECYCLE_BIN_ICON);
        bin.enable_autotype = Some(false);
        bin.enable_searching = Some(false);
        bin.id()
    };
    debug_assert!(matches!(
        db.group(id).and_then(|g| g.icon().cloned()),
        Some(Icon::BuiltIn(RECYCLE_BIN_ICON))
    ));
    db.meta.recyclebin_enabled = Some(true);
    db.meta.recyclebin_uuid = Some(id.uuid());
    db.meta.recyclebin_changed = Some(Times::now());
    id
}

// ── TOTP ──────────────────────────────────────────────────────────────────

/// Fields other KeePass programs keep one-time passwords in: `otp` holds an
/// `otpauth://` address (KeePassXC), `TOTP Seed`/`TOTP Settings` come from
/// plugins and older KeePassXC, `TimeOtp-*` from KeePass 2.
const TOTP_FIELDS: [&str; 11] = [
    "otp",
    "TOTP Seed",
    "TOTP Secret",
    "TOTP Settings",
    "TimeOtp-Secret",
    "TimeOtp-Secret-Hex",
    "TimeOtp-Secret-Base32",
    "TimeOtp-Secret-Base64",
    "TimeOtp-Length",
    "TimeOtp-Period",
    "TimeOtp-Algorithm",
];

#[derive(Clone, PartialEq, Debug)]
pub struct TotpConfig {
    /// Base32, upper case, without padding.
    pub secret: String,
    pub digits: usize,
    pub period: u64,
    pub algorithm: Algorithm,
    pub issuer: Option<String>,
    pub account_name: Option<String>,
}

fn is_totp_field(name: &str) -> bool {
    TOTP_FIELDS
        .iter()
        .any(|known| known.eq_ignore_ascii_case(name))
}

fn totp_field<'a>(entry: &'a Entry, name: &str) -> Option<&'a str> {
    entry
        .fields
        .iter()
        .find(|(key, value)| key.eq_ignore_ascii_case(name) && !value.trim().is_empty())
        .map(|(_, value)| value.trim())
}

pub fn has_totp(entry: &Entry) -> bool {
    totp_config(entry).is_some()
}

/// `None` when the entry has no one-time password, `Some(Err)` when it has one
/// that cannot be used here.
pub fn totp_config(entry: &Entry) -> Option<Result<TotpConfig, String>> {
    if let Some(value) = totp_field(entry, "otp") {
        return Some(parse_totp_value(value));
    }
    if let Some(seed) =
        totp_field(entry, "TOTP Seed").or_else(|| totp_field(entry, "TOTP Secret"))
    {
        return Some(parse_totp_value(seed).and_then(|config| {
            match totp_field(entry, "TOTP Settings") {
                Some(settings) => apply_totp_settings(config, settings),
                None => Ok(config),
            }
        }));
    }
    let secret = if let Some(value) = totp_field(entry, "TimeOtp-Secret-Base32") {
        normalize_totp_secret(value)
    } else {
        let bytes = if let Some(value) = totp_field(entry, "TimeOtp-Secret") {
            Ok(value.as_bytes().to_vec())
        } else if let Some(value) = totp_field(entry, "TimeOtp-Secret-Hex") {
            hex::decode(value).map_err(|_| "The one-time password secret is not valid hex")
        } else {
            let value = totp_field(entry, "TimeOtp-Secret-Base64")?;
            use base64::Engine;
            base64::engine::general_purpose::STANDARD
                .decode(value)
                .map_err(|_| "The one-time password secret is not valid Base64")
        };
        match bytes {
            Ok(bytes) => match Secret::Raw(bytes).to_encoded() {
                Secret::Encoded(secret) => normalize_totp_secret(&secret),
                Secret::Raw(_) => return None,
            },
            Err(message) => return Some(Err(message.to_string())),
        }
    };
    Some(time_otp_config(entry, secret))
}

fn time_otp_config(entry: &Entry, secret: String) -> Result<TotpConfig, String> {
    let algorithm = match totp_field(entry, "TimeOtp-Algorithm") {
        Some(value) => parse_totp_algorithm(value)?,
        None => Algorithm::SHA1,
    };
    Ok(TotpConfig {
        secret,
        digits: parse_totp_digits(totp_field(entry, "TimeOtp-Length"))?,
        period: parse_totp_period(totp_field(entry, "TimeOtp-Period"))?,
        algorithm,
        issuer: None,
        account_name: None,
    })
}

/// `TOTP Settings` is `<period>;<digits>`, with `S` in place of the digits for
/// Steam's own code format.
fn apply_totp_settings(mut config: TotpConfig, settings: &str) -> Result<TotpConfig, String> {
    let mut parts = settings.split(';').map(str::trim);
    config.period = parse_totp_period(parts.next().filter(|part| !part.is_empty()))?;
    config.digits = parse_totp_digits(parts.next().filter(|part| !part.is_empty()))?;
    Ok(config)
}

/// The value the editor starts from: the stored text for a plain seed or an
/// `otpauth://` address, otherwise an address with the same settings.
fn totp_input(entry: &Entry) -> Option<String> {
    if let Some(value) = totp_field(entry, "otp") {
        return Some(value.to_string());
    }
    match totp_config(entry)? {
        Ok(config) => Some(totp_uri(&config)),
        Err(_) => TOTP_FIELDS
            .iter()
            .find_map(|name| totp_field(entry, name))
            .map(str::to_string),
    }
}

pub fn parse_totp_value(value: &str) -> Result<TotpConfig, String> {
    let raw = value.trim();
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("otpauth://hotp/") {
        return Err("Counter-based one-time passwords (HOTP) are not supported.".to_string());
    }
    if !lower.starts_with("otpauth://totp/") {
        let secret = normalize_totp_secret(raw);
        if secret.is_empty() {
            return Err("The one-time password has no secret.".to_string());
        }
        return Ok(TotpConfig {
            secret,
            digits: 6,
            period: 30,
            algorithm: Algorithm::SHA1,
            issuer: None,
            account_name: None,
        });
    }

    let (address, query) = raw.split_once('?').unwrap_or((raw, ""));
    let secret = query_param(query, "secret")
        .map(|secret| normalize_totp_secret(&secret))
        .filter(|secret| !secret.is_empty())
        .ok_or_else(|| "The one-time password has no secret.".to_string())?;
    if query_param(query, "encoder").is_some_and(|value| value.eq_ignore_ascii_case("steam")) {
        return Err(STEAM_UNSUPPORTED.to_string());
    }
    let label = address
        .rsplit_once('/')
        .map(|(_, label)| decode_url_component(label))
        .unwrap_or_default();
    let account = label
        .split_once(':')
        .map_or(label.as_str(), |(_, account)| account)
        .trim();
    let algorithm = match query_param(query, "algorithm").filter(|value| !value.is_empty()) {
        Some(value) => parse_totp_algorithm(&value)?,
        None => Algorithm::SHA1,
    };
    Ok(TotpConfig {
        secret,
        digits: parse_totp_digits(query_param(query, "digits").as_deref())?,
        period: parse_totp_period(
            query_param(query, "period")
                .or_else(|| query_param(query, "step"))
                .as_deref(),
        )?,
        algorithm,
        issuer: query_param(query, "issuer").filter(|issuer| !issuer.trim().is_empty()),
        account_name: (!account.is_empty()).then(|| account.to_string()),
    })
}

const STEAM_UNSUPPORTED: &str = "Steam codes are not supported.";

fn parse_totp_digits(value: Option<&str>) -> Result<usize, String> {
    match value.map(str::trim) {
        None | Some("") => Ok(6),
        Some(value) if value.eq_ignore_ascii_case("s") => Err(STEAM_UNSUPPORTED.to_string()),
        Some(value) => value
            .parse()
            .ok()
            .filter(|digits| (6..=8).contains(digits))
            .ok_or_else(|| format!("One-time passwords with {value} digits are not supported.")),
    }
}

fn parse_totp_period(value: Option<&str>) -> Result<u64, String> {
    match value.map(str::trim) {
        None | Some("") => Ok(30),
        Some(value) => value
            .parse()
            .ok()
            .filter(|period| *period > 0)
            .ok_or_else(|| format!("\"{value}\" is not a valid one-time password period.")),
    }
}

fn parse_totp_algorithm(value: &str) -> Result<Algorithm, String> {
    let name = value.trim().to_ascii_uppercase();
    match name.trim_start_matches("HMAC-") {
        "SHA1" | "SHA-1" => Ok(Algorithm::SHA1),
        "SHA256" | "SHA-256" => Ok(Algorithm::SHA256),
        "SHA512" | "SHA-512" => Ok(Algorithm::SHA512),
        _ => Err(format!("The algorithm \"{value}\" is not supported.")),
    }
}

fn normalize_totp_secret(value: &str) -> String {
    value
        .chars()
        .filter(|ch| !ch.is_whitespace() && *ch != '=' && *ch != '-')
        .flat_map(char::to_uppercase)
        .collect()
}

fn query_param(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|part| {
        let (key, value) = part.split_once('=').unwrap_or((part, ""));
        decode_url_component(key)
            .eq_ignore_ascii_case(name)
            .then(|| decode_url_component(value))
    })
}

fn decode_url_component(value: &str) -> String {
    let value = value.replace('+', " ");
    urlencoding::decode(&value)
        .map(|decoded| decoded.into_owned())
        .unwrap_or(value)
}

fn totp_storage_value(input: &str, title: &str, username: &str) -> String {
    let input = input.trim();
    let is_uri = input.to_ascii_lowercase().starts_with("otpauth://");
    let Ok(mut config) = parse_totp_value(input) else {
        return input.to_string();
    };
    if is_uri {
        return input.to_string();
    }
    config.issuer = Some(title.to_string()).filter(|title| !title.is_empty());
    config.account_name = Some(if username.is_empty() { title } else { username })
        .filter(|name| !name.is_empty())
        .map(str::to_string);
    totp_uri(&config)
}

fn totp_uri(config: &TotpConfig) -> String {
    let account = config.account_name.as_deref().unwrap_or("account");
    let label = match &config.issuer {
        Some(issuer) => format!("{issuer}:{account}"),
        None => account.to_string(),
    };
    let algorithm = match config.algorithm {
        Algorithm::SHA1 => "SHA1",
        Algorithm::SHA256 => "SHA256",
        Algorithm::SHA512 => "SHA512",
    };
    let mut uri = format!(
        "otpauth://totp/{}?secret={}&algorithm={algorithm}&digits={}&period={}",
        urlencoding::encode(&label),
        config.secret,
        config.digits,
        config.period,
    );
    if let Some(issuer) = &config.issuer {
        uri.push_str("&issuer=");
        uri.push_str(&urlencoding::encode(issuer));
    }
    uri
}

pub fn generate_totp_code(config: &TotpConfig, now: u64) -> Result<String, String> {
    let secret = Secret::Encoded(config.secret.clone())
        .to_bytes()
        .map_err(|_| "The one-time password secret is not valid Base32.".to_string())?;
    let totp = TOTP::new_unchecked(
        config.algorithm,
        config.digits,
        1,
        config.period.max(1),
        secret,
        None,
        String::new(),
    );
    Ok(totp.generate(now))
}

pub fn totp_remaining_secs(config: &TotpConfig, now: u64) -> u64 {
    let period = config.period.max(1);
    period - (now % period)
}

// ── Password generator ────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq)]
pub struct GeneratorOptions {
    pub length: usize,
    pub uppercase: bool,
    pub lowercase: bool,
    pub digits: bool,
    pub symbols: bool,
}

impl Default for GeneratorOptions {
    fn default() -> Self {
        Self {
            length: 20,
            uppercase: true,
            lowercase: true,
            digits: true,
            symbols: true,
        }
    }
}

pub fn generate_password(options: &GeneratorOptions) -> Result<String, String> {
    let sets: Vec<&[u8]> = [
        (options.uppercase, &b"ABCDEFGHIJKLMNOPQRSTUVWXYZ"[..]),
        (options.lowercase, b"abcdefghijklmnopqrstuvwxyz"),
        (options.digits, b"0123456789"),
        (options.symbols, b"!@#$%^&*()-_=+[]{}|;:,.<>?/~`"),
    ]
    .into_iter()
    .filter_map(|(enabled, set)| enabled.then_some(set))
    .collect();
    if sets.is_empty() {
        return Err("Choose at least one kind of character.".to_string());
    }

    let all = sets.concat();
    let length = options.length.max(sets.len());
    let mut password = Vec::with_capacity(length);
    // One of each kind first, so sites that insist on them accept the result.
    for set in &sets {
        password.push(set[random_below(set.len())?]);
    }
    while password.len() < length {
        password.push(all[random_below(all.len())?]);
    }
    for i in (1..password.len()).rev() {
        password.swap(i, random_below(i + 1)?);
    }
    String::from_utf8(password).map_err(|e| e.to_string())
}

/// An unbiased random number below `limit` (1..=256).
fn random_below(limit: usize) -> Result<usize, String> {
    let usable = 256 - 256 % limit;
    loop {
        let mut byte = [0u8; 1];
        getrandom::fill(&mut byte)
            .map_err(|e| format!("The system gave no secure random numbers: {e}"))?;
        let value = byte[0] as usize;
        if value < usable {
            return Ok(value % limit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSWORD: &str = "correct horse";

    fn cheap_database() -> Database {
        let mut db = new_database("test.kdbx");
        db.config.kdf_config = KdfConfig::Aes { rounds: 10 };
        db
    }

    fn form(title: &str) -> EntryForm {
        EntryForm {
            title: title.to_string(),
            username: "alice".to_string(),
            password: "s3cret".to_string(),
            ..Default::default()
        }
    }

    fn add(db: &mut Database, title: &str, group: Option<GroupId>) -> EntryId {
        create_entry(
            db,
            &EntryForm {
                group,
                ..form(title)
            },
        )
        .unwrap()
    }

    fn history_len(db: &Database, id: EntryId) -> usize {
        db.entry(id)
            .unwrap()
            .history
            .as_ref()
            .map_or(0, |history| history.get_entries().len())
    }

    fn titles(db: &Database, filter: EntryFilter) -> Vec<String> {
        entries(db, &filter).into_iter().map(|e| e.title).collect()
    }

    #[test]
    fn saved_vault_opens_again_with_the_same_content() {
        let mut db = cheap_database();
        let group = create_group(&mut db, None, "Work");
        let id = add(&mut db, "Mail", Some(group));
        let bytes = encrypt(&db, PASSWORD).unwrap();

        let opened = open(&bytes, PASSWORD).unwrap();
        assert!(opened.converted_from.is_none());
        let entry = opened.db.entry(id).unwrap();
        assert_eq!(entry.get_password(), Some("s3cret"));
        assert!(entry.fields["Password"].is_protected());
        assert_eq!(entry.parent().name, "Work");
    }

    #[test]
    fn wrong_password_has_a_readable_message() {
        let bytes = encrypt(&cheap_database(), PASSWORD).unwrap();
        let error = open(&bytes, "nope").err().unwrap();
        assert!(error.starts_with("Wrong master password"), "{error}");
        let error = open(b"not a vault at all", PASSWORD).err().unwrap();
        assert!(error.starts_with("This file could not be read"), "{error}");
    }

    #[test]
    fn older_format_is_converted_when_saving() {
        let bytes = include_bytes!("../tests/data/kdbx3.kdbx");
        let opened = open(bytes, "demopass").unwrap();
        assert_eq!(opened.converted_from.as_deref(), Some("KDBX 3"));
        let before = titles(&opened.db, EntryFilter::All);
        assert!(!before.is_empty());

        let saved = encrypt(&opened.db, "demopass").unwrap();
        let again = open(&saved, "demopass").unwrap();
        assert!(again.converted_from.is_none());
        assert_eq!(titles(&again.db, EntryFilter::All), before);
        for view in entries(&opened.db, &EntryFilter::All) {
            assert_eq!(
                opened.db.entry(view.id).unwrap().fields,
                again.db.entry(view.id).unwrap().fields
            );
        }
    }

    #[test]
    fn kdbx_4_1_vault_survives_a_round_trip() {
        let bytes = include_bytes!("../tests/data/kdbx41.kdbx");
        let opened = open(bytes, "demopass").unwrap();
        let saved = encrypt(&opened.db, "demopass").unwrap();
        assert!(open(&saved, "demopass").unwrap().db == opened.db);
    }

    #[test]
    fn a_group_lists_the_entries_its_badge_counts() {
        let mut db = cheap_database();
        let outer = create_group(&mut db, None, "Outer");
        let inner = create_group(&mut db, Some(outer), "Inner");
        add(&mut db, "deep", Some(inner));
        for group in groups(&db) {
            assert_eq!(
                group.entry_count,
                entries(&db, &EntryFilter::Group(group.id)).len()
            );
        }
        assert_eq!(titles(&db, EntryFilter::Group(outer)), ["deep"]);
    }

    #[test]
    fn deleting_goes_through_the_recycle_bin() {
        let mut db = cheap_database();
        let id = add(&mut db, "old", None);
        add(&mut db, "kept", None);

        assert_eq!(delete_entry(&mut db, id), Ok(Deletion::Recycled));
        assert_eq!(titles(&db, EntryFilter::All), ["kept"]);
        assert_eq!(titles(&db, EntryFilter::Search("ol".into())), [""; 0]);
        let bin = db.recycle_bin().unwrap().id();
        assert_eq!(titles(&db, EntryFilter::Group(bin)), ["old"]);

        assert_eq!(delete_entry(&mut db, id), Ok(Deletion::Permanent));
        assert!(db.entry(id).is_none());
        assert!(db.deleted_objects.contains_key(&id.uuid()));
    }

    #[test]
    fn moving_an_entry_out_of_the_recycle_bin_restores_it() {
        let mut db = cheap_database();
        let work = create_group(&mut db, None, "Work");
        let id = add(&mut db, "back", Some(work));
        delete_entry(&mut db, id).unwrap();
        restore_entry(&mut db, id).unwrap();
        assert_eq!(titles(&db, EntryFilter::Group(work)), ["back"]);

        delete_entry(&mut db, id).unwrap();
        let mut form = EntryForm::from_entry(&db, id).unwrap();
        form.group = Some(db.root().id());
        assert_eq!(update_entry(&mut db, id, &form), Ok(true));
        assert!(!is_recycled(&db, id));
        assert_eq!(titles(&db, EntryFilter::All), ["back"]);
    }

    #[test]
    fn a_vault_without_a_recycle_bin_deletes_for_good() {
        let mut db = cheap_database();
        db.meta.recyclebin_enabled = Some(false);
        let id = add(&mut db, "gone", None);
        assert_eq!(delete_entry(&mut db, id), Ok(Deletion::Permanent));
        assert!(db.recycle_bin().is_none());
    }

    #[test]
    fn editing_keeps_history_and_untouched_fields() {
        let mut db = cheap_database();
        let id = add(&mut db, "Mail", None);
        {
            let mut entry = db.entry_mut(id).unwrap();
            entry.set_protected("UserName", "alice");
            entry.set_unprotected("Empty", "");
            entry.set_protected("PIN", "1234");
            entry.set_unprotected("TOTP Seed", "JBSWY3DPEHPK3PXP");
            entry.set_unprotected("TOTP Settings", "60;8");
        }

        let form = EntryForm::from_entry(&db, id).unwrap();
        assert_eq!(update_entry(&mut db, id, &form), Ok(false));
        assert_eq!(history_len(&db, id), 0);

        let form = EntryForm {
            notes: "hello".into(),
            ..form
        };
        assert_eq!(update_entry(&mut db, id, &form), Ok(true));
        let entry = db.entry(id).unwrap();
        assert_eq!(entry.get("Notes"), Some("hello"));
        assert!(entry.fields["UserName"].is_protected());
        assert!(entry.fields["PIN"].is_protected());
        assert_eq!(entry.get("Empty"), Some(""));
        assert_eq!(entry.get("TOTP Seed"), Some("JBSWY3DPEHPK3PXP"));
        assert_eq!(entry.get("TOTP Settings"), Some("60;8"));
        assert_eq!(history_len(&db, id), 1);
    }

    #[test]
    fn changing_totp_replaces_every_old_totp_field() {
        let mut db = cheap_database();
        let id = add(&mut db, "Mail", None);
        {
            let mut entry = db.entry_mut(id).unwrap();
            entry.set_unprotected("TOTP Seed", "JBSWY3DPEHPK3PXP");
            entry.set_unprotected("TOTP Settings", "60;8");
        }
        let form = EntryForm {
            totp: "GEZDGNBVGY3TQOJQ".into(),
            ..EntryForm::from_entry(&db, id).unwrap()
        };
        update_entry(&mut db, id, &form).unwrap();
        let entry = db.entry(id).unwrap();
        assert!(!entry.fields.contains_key("TOTP Settings"));
        let config = totp_config(&entry).unwrap().unwrap();
        assert_eq!((config.period, config.digits), (30, 6));
        assert_eq!(config.secret, "GEZDGNBVGY3TQOJQ");
        assert_eq!(config.issuer.as_deref(), Some("Mail"));
    }

    #[test]
    fn unusable_totp_is_refused_but_an_existing_one_is_left_alone() {
        let mut db = cheap_database();
        let bad = EntryForm {
            totp: "not base32!".into(),
            ..form("x")
        };
        assert!(create_entry(&mut db, &bad).is_err());

        let id = add(&mut db, "Steam", None);
        let steam = "otpauth://totp/Steam:a?secret=JBSWY3DPEHPK3PXP&digits=5&encoder=steam";
        db.entry_mut(id).unwrap().set_protected("otp", steam);
        let form = EntryForm {
            notes: "n".into(),
            ..EntryForm::from_entry(&db, id).unwrap()
        };
        assert_eq!(update_entry(&mut db, id, &form), Ok(true));
        assert_eq!(db.entry(id).unwrap().get("otp"), Some(steam));
    }

    #[test]
    fn custom_fields_cannot_shadow_built_in_ones() {
        let custom = |name: &str| EntryForm {
            custom: vec![CustomField {
                name: name.into(),
                value: "v".into(),
                protected: false,
            }],
            ..form("x")
        };
        for name in ["Password", "password", " URL ", "otp", "TimeOtp-Period", ""] {
            assert!(custom(name).validate().is_err(), "{name:?} was accepted");
        }
        assert!(custom("PIN").validate().is_ok());
        let mut twice = custom("PIN");
        twice.custom.push(CustomField {
            name: "PIN ".into(),
            ..Default::default()
        });
        assert!(twice.validate().is_err());
    }

    #[test]
    fn totp_formats_of_other_programs_give_the_standard_codes() {
        // RFC 6238 appendix B, T = 59 s.
        let sha1 = "12345678901234567890";
        let cases: [(&[(&str, &str)], &str); 5] = [
            (
                &[("otp", "otpauth://totp/a?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&digits=8")],
                "94287082",
            ),
            (
                &[
                    ("TOTP Seed", "gezd gnbv gy3t qojq gezd gnbv gy3t qojq"),
                    ("TOTP Settings", "30;8"),
                ],
                "94287082",
            ),
            (&[("TimeOtp-Secret", sha1), ("TimeOtp-Length", "8")], "94287082"),
            (
                &[
                    ("TimeOtp-Secret", "12345678901234567890123456789012"),
                    ("TimeOtp-Length", "8"),
                    ("TimeOtp-Algorithm", "HMAC-SHA-256"),
                ],
                "46119246",
            ),
            (
                &[
                    ("TimeOtp-Secret-Hex", "3132333435363738393031323334353637383930"),
                    ("TimeOtp-Length", "8"),
                ],
                "94287082",
            ),
        ];
        for (fields, expected) in cases {
            let mut db = cheap_database();
            let id = add(&mut db, "t", None);
            for (name, value) in fields {
                db.entry_mut(id).unwrap().set_unprotected(*name, *value);
            }
            let config = totp_config(&db.entry(id).unwrap()).unwrap().unwrap();
            assert_eq!(generate_totp_code(&config, 59).unwrap(), expected);
            // The editor's starting value means the same thing.
            let form = EntryForm::from_entry(&db, id).unwrap();
            let config = parse_totp_value(&form.totp).unwrap();
            assert_eq!(generate_totp_code(&config, 59).unwrap(), expected);
        }
    }

    #[test]
    fn unsupported_totp_is_an_error_instead_of_a_wrong_code() {
        for value in [
            "otpauth://totp/a?secret=JBSWY3DPEHPK3PXP&digits=5",
            "otpauth://totp/a?secret=JBSWY3DPEHPK3PXP&encoder=steam",
            "otpauth://totp/a?secret=JBSWY3DPEHPK3PXP&algorithm=MD5",
            "otpauth://hotp/a?secret=JBSWY3DPEHPK3PXP&counter=1",
            "otpauth://totp/a?digits=6",
        ] {
            assert!(parse_totp_value(value).is_err(), "{value}");
        }
    }

    #[test]
    fn only_web_addresses_become_links() {
        for (url, expected) in [
            ("https://example.com/a", Some("https://example.com/a")),
            ("example.com/login", Some("https://example.com/login")),
            ("example.com:8443", Some("https://example.com:8443")),
            ("localhost:8080", Some("https://localhost:8080")),
            ("javascript:alert(1)//a.b", None),
            ("javascript://a.b/%0aalert(1)", None),
            ("data:text/html,a.b", None),
            ("cmd://ssh host", None),
            ("office printer", None),
            ("", None),
        ] {
            assert_eq!(link_target(url).as_deref(), expected, "{url:?}");
        }
    }

    #[test]
    fn generated_passwords_have_the_length_and_every_chosen_kind() {
        for _ in 0..200 {
            let password = generate_password(&GeneratorOptions {
                length: 4,
                ..Default::default()
            })
            .unwrap();
            assert_eq!(password.len(), 4);
            assert!(password.chars().any(|c| c.is_ascii_uppercase()));
            assert!(password.chars().any(|c| c.is_ascii_lowercase()));
            assert!(password.chars().any(|c| c.is_ascii_digit()));
            assert!(password.chars().any(|c| c.is_ascii_punctuation()));
        }
        assert!(generate_password(&GeneratorOptions {
            uppercase: false,
            lowercase: false,
            digits: false,
            symbols: false,
            length: 10,
        })
        .is_err());
    }

    #[test]
    fn vault_files_are_recognised_in_any_letter_case() {
        assert!(is_vault_file("a.kdbx"));
        assert!(is_vault_file("A.KDBX"));
        assert!(!is_vault_file(".kdbx"));
        assert!(!is_vault_file("a.kdbx.bak"));
    }
}
