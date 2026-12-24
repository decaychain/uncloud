//! Mail logic without any UI: addresses, answers, forwards and list merging.

use uncloud_common::{
    MailAccountResponse, MailAddressDto, MailComposeMode, MailDraftResponse, MailIdentityResponse,
    MailMessageDetailResponse, MailMessageSummaryResponse, UpsertMailDraftRequest,
};

// ── Addresses ──────────────────────────────────────────────────────────────

pub fn address_key(address: &str) -> String {
    address.trim().to_ascii_lowercase()
}

/// For reading: `Name <mail>`.
pub fn format_address(address: &MailAddressDto) -> String {
    let email = address.address.trim();
    match address.name.as_deref().map(str::trim) {
        Some(name) if !name.is_empty() && !name.eq_ignore_ascii_case(email) => {
            format!("{name} <{email}>")
        }
        _ => email.to_string(),
    }
}

/// For the address fields: names that `parse_addresses` would split are quoted.
pub fn address_line(addresses: &[MailAddressDto]) -> String {
    addresses
        .iter()
        .filter(|address| !address.address.trim().is_empty())
        .map(|address| match address.name.as_deref().map(str::trim) {
            Some(name) if name.contains([',', ';', '"', '<', '>', '\\']) => {
                let name = name.replace('\\', "\\\\").replace('"', "\\\"");
                format!("\"{name}\" <{}>", address.address.trim())
            }
            _ => format_address(address),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Reads an address field. Separators inside quotes and angle brackets do not
/// count, and neither does the comma of an unquoted `Last, First <mail>`.
pub fn parse_addresses(input: &str) -> Vec<MailAddressDto> {
    let mut parts: Vec<String> = Vec::new();
    let mut part = String::new();
    let mut quoted = false;
    let mut escaped = false;
    let mut in_brackets = false;
    for c in input.chars() {
        let separates = !quoted && !in_brackets && matches!(c, ',' | ';' | '\n');
        if separates {
            parts.push(std::mem::take(&mut part));
            continue;
        }
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '<' if !quoted => in_brackets = true,
            '>' if !quoted => in_brackets = false,
            _ => {}
        }
        part.push(c);
    }
    parts.push(part);

    let mut addresses = Vec::new();
    let mut name_start: Vec<String> = Vec::new();
    for part in parts
        .iter()
        .map(|part| part.trim())
        .filter(|p| !p.is_empty())
    {
        if !part.contains('@') {
            name_start.push(part.to_string());
            continue;
        }
        let mut address = parse_address(part);
        if part.contains('<') && !name_start.is_empty() {
            let rest = address.name.take().unwrap_or_default();
            name_start.push(rest);
            address.name = Some(
                std::mem::take(&mut name_start)
                    .join(", ")
                    .trim_end_matches([',', ' '])
                    .to_string(),
            );
        } else {
            addresses.extend(name_start.drain(..).map(|part| parse_address(&part)));
        }
        addresses.push(address);
    }
    addresses.extend(name_start.drain(..).map(|part| parse_address(&part)));
    addresses
}

fn parse_address(part: &str) -> MailAddressDto {
    let (name, address) = match part.rsplit_once('<') {
        Some((name, address)) => (name.trim(), address.trim_end_matches('>').trim()),
        None => ("", part),
    };
    let name = match name
        .strip_prefix('"')
        .and_then(|name| name.strip_suffix('"'))
    {
        Some(quoted) => {
            let mut out = String::new();
            let mut chars = quoted.chars();
            while let Some(c) = chars.next() {
                out.push(if c == '\\' {
                    chars.next().unwrap_or('\\')
                } else {
                    c
                });
            }
            out
        }
        None => name.to_string(),
    };
    MailAddressDto {
        name: (!name.is_empty()).then_some(name),
        address: address.to_string(),
    }
}

fn is_plausible_address(address: &str) -> bool {
    address
        .split_once('@')
        .is_some_and(|(local, host)| !local.is_empty() && !host.is_empty() && !host.contains('@'))
        && !address.contains(char::is_whitespace)
}

pub fn own_addresses(
    account: Option<&MailAccountResponse>,
    identities: &[MailIdentityResponse],
) -> Vec<String> {
    let mut own: Vec<String> = account
        .map(|account| address_key(&account.email_address))
        .into_iter()
        .chain(
            identities
                .iter()
                .map(|identity| address_key(&identity.email_address)),
        )
        .filter(|key| !key.is_empty())
        .collect();
    own.dedup();
    own
}

pub fn identity_label(identity: &MailIdentityResponse) -> String {
    format!("{} <{}>", identity.display_name, identity.email_address)
}

pub fn default_identity_id(identities: &[MailIdentityResponse], account_id: &str) -> String {
    let of_account = |identity: &&MailIdentityResponse| identity.account_id == account_id;
    identities
        .iter()
        .filter(of_account)
        .find(|identity| identity.is_default)
        .or_else(|| identities.iter().find(of_account))
        .map(|identity| identity.id.clone())
        .unwrap_or_default()
}

// ── Answers and forwards ───────────────────────────────────────────────────

/// Who gets the answer. An own message is answered to the people it went to.
pub fn reply_recipients(
    message: &MailMessageSummaryResponse,
    own: &[String],
) -> Vec<MailAddressDto> {
    let sent_by_me = message
        .from
        .iter()
        .any(|from| own.contains(&address_key(&from.address)));
    if sent_by_me && !message.to.is_empty() {
        message.to.clone()
    } else if message.reply_to.is_empty() {
        message.from.clone()
    } else {
        message.reply_to.clone()
    }
}

/// "To" and "Cc" of an answer to everyone, without own addresses and without
/// naming anyone twice.
pub fn reply_all_recipients(
    message: &MailMessageSummaryResponse,
    own: &[String],
) -> (Vec<MailAddressDto>, Vec<MailAddressDto>) {
    let mut seen = own.to_vec();
    let mut unique = |addresses: &[MailAddressDto]| -> Vec<MailAddressDto> {
        addresses
            .iter()
            .filter(|address| {
                let key = address_key(&address.address);
                let new = !key.is_empty() && !seen.contains(&key);
                if new {
                    seen.push(key);
                }
                new
            })
            .cloned()
            .collect()
    };
    let to = unique(&reply_recipients(message, own));
    let mut cc = unique(&message.to);
    cc.extend(unique(&message.cc));
    if to.is_empty() && cc.is_empty() {
        // A note to oneself.
        return (reply_recipients(message, own), cc);
    }
    if to.is_empty() {
        return (cc, Vec::new());
    }
    (to, cc)
}

fn has_prefix(subject: &str, prefix: &str) -> bool {
    subject
        .get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
}

pub fn reply_subject(subject: &str) -> String {
    let subject = subject.trim();
    if has_prefix(subject, "re:") {
        subject.to_string()
    } else {
        format!("Re: {subject}")
    }
}

pub fn forward_subject(subject: &str) -> String {
    let subject = subject.trim();
    if has_prefix(subject, "fwd:") || has_prefix(subject, "fw:") {
        subject.to_string()
    } else {
        format!("Fwd: {subject}")
    }
}

pub fn reply_references(message: &MailMessageSummaryResponse) -> Vec<String> {
    let mut references = message.references.clone();
    if references.is_empty() {
        references.extend(message.in_reply_to.clone());
    }
    references.extend(message.message_id.clone());
    let mut seen = Vec::new();
    for reference in references {
        let reference = reference.trim().to_string();
        if !reference.is_empty() && !seen.contains(&reference) {
            seen.push(reference);
        }
    }
    seen
}

pub fn reply_quote_html(row: &MailMessageDetailResponse, date: &str) -> String {
    format!(
        "<p>On {}, {} wrote:</p><blockquote>{}</blockquote>",
        escape_html(date),
        escape_html(&message_sender(&row.message)),
        quoted_html(row)
    )
}

pub fn forward_quote_html(row: &MailMessageDetailResponse, date: &str) -> String {
    format!(
        concat!(
            "<p>---------- Forwarded message ---------</p>",
            "<p><strong>From:</strong> {}<br><strong>Date:</strong> {}<br>",
            "<strong>Subject:</strong> {}<br><strong>To:</strong> {}</p>{}",
        ),
        escape_html(&message_sender(&row.message)),
        escape_html(date),
        escape_html(&message_subject(&row.message)),
        escape_html(&message_recipients(&row.message)),
        quoted_html(row),
    )
}

fn quoted_html(row: &MailMessageDetailResponse) -> String {
    row.body_html
        .clone()
        .filter(|html| !html.trim().is_empty())
        .unwrap_or_else(|| {
            let text = row.body_text.as_deref().filter(|t| !t.trim().is_empty());
            plain_text_to_html(text.or(row.message.snippet.as_deref()).unwrap_or_default())
        })
}

/// The text a compose window starts with: room to write, the sender's
/// signature, then the quoted message.
pub fn start_body_html(signature: Option<&str>, quote: Option<&str>) -> String {
    let signature = signature
        .map(str::trim)
        .filter(|signature| !signature.is_empty())
        .map(|signature| {
            let lines = signature
                .lines()
                .map(escape_html)
                .collect::<Vec<_>>()
                .join("<br>");
            format!("<p>-- <br>{lines}</p>")
        });
    if signature.is_none() && quote.is_none() {
        return String::new();
    }
    format!(
        "<p></p>{}{}",
        signature.unwrap_or_default(),
        quote.unwrap_or_default()
    )
}

pub fn plain_text_to_html(input: &str) -> String {
    input
        .replace("\r\n", "\n")
        .trim()
        .split("\n\n")
        .filter(|part| !part.trim().is_empty())
        .map(|part| {
            let lines = part
                .lines()
                .map(escape_html)
                .collect::<Vec<_>>()
                .join("<br>");
            format!("<p>{lines}</p>")
        })
        .collect()
}

fn escape_html(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

// ── Messages ───────────────────────────────────────────────────────────────

pub fn message_subject(message: &MailMessageSummaryResponse) -> String {
    message
        .subject
        .clone()
        .filter(|subject| !subject.trim().is_empty())
        .unwrap_or_else(|| "(no subject)".to_string())
}

pub fn message_sender(message: &MailMessageSummaryResponse) -> String {
    message
        .from
        .first()
        .map(format_address)
        .unwrap_or_else(|| "Unknown sender".to_string())
}

pub fn message_recipients(message: &MailMessageSummaryResponse) -> String {
    if message.to.is_empty() {
        return "Undisclosed recipients".to_string();
    }
    message
        .to
        .iter()
        .map(format_address)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Puts a fresh first page over a list that may hold more pages. Returns the
/// list and whether the caller keeps its cursor, which points past the old end.
pub fn merge_first_page(
    current: Vec<MailMessageSummaryResponse>,
    page: Vec<MailMessageSummaryResponse>,
    page_has_more: bool,
) -> (Vec<MailMessageSummaryResponse>, bool) {
    let Some(oldest) = page.last().map(|message| message.uid) else {
        return (page, false);
    };
    let reaches_current = current.first().is_some_and(|message| message.uid >= oldest);
    if !page_has_more || !reaches_current {
        return (page, false);
    }
    let older: Vec<_> = current
        .into_iter()
        .filter(|message| message.uid < oldest)
        .collect();
    if older.is_empty() {
        return (page, false);
    }
    let mut merged = page;
    merged.extend(older);
    (merged, true)
}

// ── Drafts ─────────────────────────────────────────────────────────────────

/// What the compose window edits.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ComposeForm {
    pub identity_id: String,
    pub mode: MailComposeMode,
    pub source_message_id: Option<String>,
    pub to: String,
    pub cc: String,
    pub bcc: String,
    pub subject: String,
    pub body_text: String,
    pub body_html: String,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
}

impl ComposeForm {
    pub fn from_draft(draft: &MailDraftResponse) -> Self {
        Self {
            identity_id: draft.identity_id.clone().unwrap_or_default(),
            mode: draft.mode,
            source_message_id: draft.source_message_id.clone(),
            to: address_line(&draft.to),
            cc: address_line(&draft.cc),
            bcc: address_line(&draft.bcc),
            subject: draft.subject.clone(),
            body_text: draft.body_text.clone(),
            body_html: draft
                .body_html
                .clone()
                .unwrap_or_else(|| plain_text_to_html(&draft.body_text)),
            in_reply_to: draft.in_reply_to.clone(),
            references: draft.references.clone(),
        }
    }

    pub fn to_draft_request(&self) -> UpsertMailDraftRequest {
        UpsertMailDraftRequest {
            identity_id: non_empty(&self.identity_id),
            mode: self.mode,
            source_message_id: self.source_message_id.clone(),
            to: parse_addresses(&self.to),
            cc: parse_addresses(&self.cc),
            bcc: parse_addresses(&self.bcc),
            subject: self.subject.clone(),
            body_text: self.body_text.clone(),
            body_html: non_empty(&self.body_html),
            in_reply_to: self.in_reply_to.clone(),
            references: self.references.clone(),
        }
    }

    /// Why the message cannot be sent, if so.
    pub fn send_problem(&self) -> Option<String> {
        let recipients: Vec<_> = [&self.to, &self.cc, &self.bcc]
            .into_iter()
            .flat_map(|field| parse_addresses(field))
            .collect();
        if recipients.is_empty() {
            return Some("Enter at least one recipient.".to_string());
        }
        recipients
            .iter()
            .find(|recipient| !is_plausible_address(&recipient.address))
            .map(|recipient| format!("\"{}\" is not a complete email address.", recipient.address))
    }
}

pub fn non_empty(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

pub fn parse_port(value: &str, name: &str) -> Result<u16, String> {
    match value.trim().parse::<u16>() {
        Ok(port) if port > 0 => Ok(port),
        _ => Err(format!("The {name} port must be a number from 1 to 65535.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(name: Option<&str>, address: &str) -> MailAddressDto {
        MailAddressDto {
            name: name.map(str::to_string),
            address: address.to_string(),
        }
    }

    fn message(uid: u32) -> MailMessageSummaryResponse {
        serde_json::from_value(serde_json::json!({
            "id": uid.to_string(), "account_id": "a", "folder_id": "f", "folder_path": "INBOX",
            "uid": uid, "message_id": format!("<{uid}@x>"), "thread_id": null,
            "in_reply_to": null, "references": [], "subject": "Hello",
            "from": [{"name": "Ann", "address": "ann@example.org"}],
            "to": [{"name": null, "address": "me@example.org"},
                   {"name": null, "address": "bob@example.org"}],
            "cc": [{"name": null, "address": "Ann@example.org"},
                   {"name": null, "address": "cy@example.org"}],
            "date": null, "internal_date": null, "flags": [], "size_bytes": null,
            "has_attachments": false, "snippet": null,
        }))
        .unwrap()
    }

    #[test]
    fn addresses_keep_names_and_commas() {
        assert_eq!(
            parse_addresses("a@x.org; Bob Ray <b@x.org>,\n\"Doe, Jane\" <j@x.org>"),
            vec![
                address(None, "a@x.org"),
                address(Some("Bob Ray"), "b@x.org"),
                address(Some("Doe, Jane"), "j@x.org"),
            ]
        );
        assert_eq!(
            parse_addresses("Doe, Jane <j@x.org>, a@x.org"),
            vec![
                address(Some("Doe, Jane"), "j@x.org"),
                address(None, "a@x.org")
            ]
        );
        assert_eq!(parse_addresses(" , ;"), vec![]);
        // Half-typed text survives a draft.
        assert_eq!(
            parse_addresses("joh, a@x.org"),
            vec![address(None, "joh"), address(None, "a@x.org")]
        );
    }

    #[test]
    fn an_address_line_reads_back_unchanged() {
        let addresses = vec![
            address(Some("Doe, \"JD\" \\ Jane"), "j@x.org"),
            address(Some("Plain Name"), "p@x.org"),
            address(None, "n@x.org"),
        ];
        assert_eq!(parse_addresses(&address_line(&addresses)), addresses);
    }

    #[test]
    fn answers_go_to_the_right_people() {
        let own = vec!["me@example.org".to_string()];
        let mut mail = message(1);
        assert_eq!(
            address_line(&reply_recipients(&mail, &own)),
            "Ann <ann@example.org>"
        );
        let (to, cc) = reply_all_recipients(&mail, &own);
        assert_eq!(address_line(&to), "Ann <ann@example.org>");
        assert_eq!(address_line(&cc), "bob@example.org, cy@example.org");

        mail.reply_to = vec![address(None, "list@example.org")];
        assert_eq!(
            address_line(&reply_recipients(&mail, &own)),
            "list@example.org"
        );

        mail.from = vec![address(None, "ME@example.org")];
        mail.to = vec![address(None, "bob@example.org")];
        assert_eq!(
            address_line(&reply_recipients(&mail, &own)),
            "bob@example.org"
        );

        mail.to = mail.from.clone();
        mail.cc.clear();
        mail.reply_to.clear();
        assert_eq!(
            address_line(&reply_all_recipients(&mail, &own).0),
            "ME@example.org"
        );
    }

    #[test]
    fn subjects_are_prefixed_once() {
        assert_eq!(reply_subject("Hi"), "Re: Hi");
        assert_eq!(reply_subject("RE: Hi"), "RE: Hi");
        assert_eq!(forward_subject("Fw: Hi"), "Fw: Hi");
        assert_eq!(reply_subject("Ré"), "Re: Ré");
    }

    #[test]
    fn a_refresh_keeps_the_pages_already_loaded() {
        let uids =
            |list: &[MailMessageSummaryResponse]| list.iter().map(|m| m.uid).collect::<Vec<_>>();
        let list = |uids: &[u32]| uids.iter().copied().map(message).collect::<Vec<_>>();

        // 8 was deleted, 11 is new.
        let (merged, kept) = merge_first_page(list(&[10, 9, 8, 7, 6]), list(&[11, 10, 9]), true);
        assert_eq!((uids(&merged), kept), (vec![11, 10, 9, 8, 7, 6], true));
        let (merged, _) = merge_first_page(list(&[10, 9, 8, 7, 6]), list(&[10, 9, 7]), true);
        assert_eq!(uids(&merged), vec![10, 9, 7, 6]);

        // More new mail than one page: the old rows would leave a gap.
        let (merged, kept) = merge_first_page(list(&[10, 9]), list(&[30, 29, 28]), true);
        assert_eq!((uids(&merged), kept), (vec![30, 29, 28], false));
        let (merged, kept) = merge_first_page(list(&[10, 9]), list(&[10]), false);
        assert_eq!((uids(&merged), kept), (vec![10], false));
        assert!(merge_first_page(list(&[10]), vec![], false).0.is_empty());
    }

    #[test]
    fn the_signature_goes_above_the_quote() {
        assert_eq!(start_body_html(None, None), "");
        assert_eq!(start_body_html(Some("  "), None), "");
        assert_eq!(
            start_body_html(Some("Jo <x>\nACME"), Some("<p>q</p>")),
            "<p></p><p>-- <br>Jo &lt;x&gt;<br>ACME</p><p>q</p>"
        );
    }

    #[test]
    fn incomplete_recipients_are_reported() {
        let form = |to: &str| ComposeForm {
            to: to.to_string(),
            ..Default::default()
        };
        assert!(form("").send_problem().is_some());
        assert!(form("a@x.org, joh").send_problem().unwrap().contains("joh"));
        assert!(form("a@").send_problem().is_some());
        assert_eq!(form("Ann <a@x.org>").send_problem(), None);
    }

    #[test]
    fn ports_are_checked() {
        assert_eq!(parse_port(" 993 ", "IMAP"), Ok(993));
        for bad in ["", "0", "70000", "abc"] {
            assert!(parse_port(bad, "IMAP").is_err());
        }
    }
}
