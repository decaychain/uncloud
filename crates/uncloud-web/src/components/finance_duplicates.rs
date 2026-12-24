//! Dialog that finds payments recorded twice and removes the extra entries.

use std::collections::{HashMap, HashSet};

use dioxus::prelude::*;
use uncloud_common::{
    AccountResponse, DuplicateTransactionGroup, DuplicateTransactionsResponse,
    FinanceCategoryResponse, TransactionMerge, TransactionResponse, DUPLICATE_PAGE_SIZE,
};

use crate::finance_summary::category_label;
use crate::hooks::use_finance;
use crate::money::format_money;

/// Payments are often booked a few days after they were entered by hand.
const NEARBY_DAYS: u32 = 3;

/// Entries that are ticked at first: the newer ones of a group without doubt.
fn preselected(groups: &[DuplicateTransactionGroup]) -> HashSet<String> {
    groups
        .iter()
        .filter(|group| group.exact)
        .flat_map(|group| group.transactions.iter().skip(1))
        .map(|t| t.id.clone())
        .collect()
}

/// A partial selection needs an explicit recipient. Never silently omit
/// an incomplete group from a batch the user expects to remove in full.
fn merges(
    groups: &[DuplicateTransactionGroup],
    selected: &HashSet<String>,
    recipients: &HashMap<String, String>,
    days: u32,
) -> Option<Vec<TransactionMerge>> {
    let mut list = Vec::new();
    for group in groups {
        let (remove_ids, keep): (Vec<_>, Vec<_>) = group
            .transactions
            .iter()
            .map(|t| t.id.clone())
            .partition(|id| selected.contains(id));
        if remove_ids.is_empty() {
            continue;
        }
        let keep_id = match keep.as_slice() {
            [] => return None,
            [only] => only.clone(),
            _ => recipients
                .get(&group.transactions[0].id)
                .filter(|id| keep.contains(id))?
                .clone(),
        };
        list.push(TransactionMerge {
            keep_id,
            remove_ids,
            revisions: group.revisions.clone(),
            days: days.into(),
        });
    }
    Some(list)
}

#[component]
pub fn DuplicatesModal(
    accounts: Vec<AccountResponse>,
    categories: Vec<FinanceCategoryResponse>,
    /// Empty for all accounts.
    account: String,
    on_close: EventHandler<()>,
    on_removed: EventHandler<()>,
) -> Element {
    let mut nearby = use_signal(|| false);
    let mut found: Signal<Option<DuplicateTransactionsResponse>> = use_signal(|| None);
    let mut selected: Signal<HashSet<String>> = use_signal(HashSet::new);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut removed: Signal<Option<u64>> = use_signal(|| None);
    let mut removing = use_signal(|| false);
    let mut search = use_signal(|| 0u32);
    let mut offset = use_signal(|| 0usize);
    let mut recipients = use_signal(HashMap::<String, String>::new);

    let scope = accounts
        .iter()
        .find(|a| a.id == account)
        .map_or("all accounts".to_string(), |a| format!("\"{}\"", a.name));

    use_effect(move || {
        let days = if nearby() { NEARBY_DAYS } else { 0 };
        let ticket = search();
        let start = offset();
        let account = account.clone();
        spawn(async move {
            let result = use_finance::find_duplicates(Some(&account), days, start).await;
            // Another search was started meanwhile.
            if *search.peek() != ticket {
                return;
            }
            match result {
                Ok(answer) if start > 0 && answer.groups.is_empty() => {
                    // The last page is gone, here or in another tab.
                    let last = (answer.total as usize).saturating_sub(1) / DUPLICATE_PAGE_SIZE;
                    offset.set(last * DUPLICATE_PAGE_SIZE);
                }
                Ok(answer) => {
                    selected.set(preselected(&answer.groups));
                    found.set(Some(answer));
                }
                Err(e) => error.set(Some(e)),
            }
        });
    });

    let mut start_search = move |start| {
        search += 1;
        offset.set(start);
        removed.set(None);
        recipients.write().clear();
        found.set(None);
        error.set(None);
        selected.write().clear();
    };

    let count = selected.read().len();
    let days = if nearby() { NEARBY_DAYS } else { 0 };
    let plan = found
        .read()
        .as_ref()
        .and_then(|answer| merges(&answer.groups, &selected.read(), &recipients.read(), days));
    let ready = plan.is_some() && count > 0;
    let remove = move |_| {
        let Some(list) = plan.clone() else { return };
        removing.set(true);
        spawn(async move {
            let result = use_finance::merge_transactions(list).await;
            removing.set(false);
            let page = *offset.peek();
            start_search(page);
            match result {
                Ok(count) => {
                    removed.set(Some(count));
                    on_removed.call(());
                }
                Err(e) => error.set(Some(e)),
            }
        });
    };

    rsx! {
        div { class: "modal modal-open",
            div { class: "modal-box max-w-2xl flex flex-col",
                h3 { class: "font-bold text-lg", "Find duplicates" }
                p { class: "text-sm opacity-70 mt-1",
                    "Entries in {scope} with the same amount on the same day. Rows of one bank statement are never counted as duplicates of each other."
                }
                label { class: "flex items-center gap-2 text-sm cursor-pointer my-3",
                    input {
                        r#type: "checkbox",
                        class: "checkbox checkbox-sm",
                        checked: nearby(),
                        disabled: removing(),
                        onchange: move |e| {
                            start_search(0);
                            nearby.set(e.checked());
                        },
                    }
                    "Also compare dates up to {NEARBY_DAYS} days apart"
                }
                if let Some(count) = removed() {
                    div { class: "alert alert-success text-sm mb-3",
                        if count == 1 { "1 entry removed." } else { "{count} entries removed." }
                    }
                }
                if let Some(e) = error() {
                    div { class: "alert alert-error text-sm mb-3", "{e}" }
                }
                div { class: "flex-1 min-h-0 overflow-y-auto space-y-3",
                    match found() {
                        None if error().is_none() => rsx! {
                            div { class: "flex justify-center py-8",
                                span { class: "loading loading-spinner loading-lg" }
                            }
                        },
                        None => rsx! {},
                        Some(answer) if answer.groups.is_empty() => rsx! {
                            p { class: "text-center py-8 opacity-60", "No duplicates found." }
                        },
                        Some(answer) => rsx! {
                            if offset() > 0 || answer.total > answer.groups.len() as u64 {
                                div { class: "flex flex-wrap gap-2 items-center text-sm",
                                    button {
                                        class: "btn btn-sm", disabled: removing() || offset() == 0,
                                        onclick: move |_| start_search(offset().saturating_sub(DUPLICATE_PAGE_SIZE)),
                                        "Previous"
                                    }
                                    span { "Groups {offset() + 1}–{offset() + answer.groups.len()} of {answer.total}" }
                                    button {
                                        class: "btn btn-sm",
                                        disabled: removing() || (offset() + answer.groups.len()) as u64 >= answer.total,
                                        onclick: move |_| start_search(offset() + DUPLICATE_PAGE_SIZE),
                                        "Next"
                                    }
                                }
                                p { class: "text-xs opacity-70", "Selections apply to this page only and reset when you change pages." }
                            }
                            for group in answer.groups {
                                DuplicateGroupCard {
                                    key: "{group.transactions[0].id}",
                                    group: group.clone(),
                                    accounts: accounts.clone(),
                                    categories: categories.clone(),
                                    selected,
                                    recipients,
                                    disabled: removing(),
                                }
                            }
                        },
                    }
                }
                p { class: "text-xs opacity-60 mt-3",
                    "The entry that stays takes over category, notes and settlement links. Removed entries cannot be restored, and importing the same bank rows again skips them."
                }
                if count > 0 && !ready {
                    p { class: "text-sm font-semibold mt-2", "Choose which entry receives the details in each group with multiple entries staying." }
                }
                div { class: "modal-action mt-3",
                    button {
                        class: "btn",
                        disabled: removing(),
                        onclick: move |_| on_close.call(()),
                        "Close"
                    }
                    button {
                        class: "btn btn-error",
                        disabled: !ready || removing(),
                        onclick: remove,
                        if removing() {
                            "Removing…"
                        } else if count == 1 {
                            "Remove 1 entry"
                        } else {
                            "Remove {count} entries"
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn DuplicateGroupCard(
    group: DuplicateTransactionGroup,
    accounts: Vec<AccountResponse>,
    categories: Vec<FinanceCategoryResponse>,
    selected: Signal<HashSet<String>>,
    recipients: Signal<HashMap<String, String>>,
    disabled: bool,
) -> Element {
    let mut recipients = recipients;
    let first = &group.transactions[0];
    let account = accounts
        .iter()
        .find(|a| a.id == first.account_id)
        .map_or("?", |a| a.name.as_str());
    let staying = group
        .transactions
        .iter()
        .filter(|t| !selected.read().contains(&t.id))
        .count();

    rsx! {
        div { class: "rounded-lg border border-base-300 p-3", "data-testid": "duplicate-group",
            div { class: "flex justify-between gap-3 text-sm mb-1",
                span { class: "opacity-70 truncate", "{account}" }
                span {
                    class: if first.amount_minor < 0 { "font-mono font-semibold text-error whitespace-nowrap" } else { "font-mono font-semibold text-success whitespace-nowrap" },
                    "{format_money(first.amount_minor, &first.currency)}"
                }
            }
            for t in group.transactions.iter() {
                DuplicateRow {
                    key: "{t.id}",
                    transaction: t.clone(),
                    category: t.category_id.as_deref().and_then(|id| category_label(&categories, id)),
                    selected,
                    group_id: first.id.clone(),
                    recipients,
                    // One entry of every group has to stay.
                    disabled: disabled || (staying == 1 && !selected.read().contains(&t.id)),
                }
                if staying > 1 && staying < group.transactions.len() && !selected.read().contains(&t.id) {
                    label { class: "flex gap-2 items-center ml-7 mb-2 text-sm",
                        input {
                            r#type: "radio",
                            class: "radio radio-sm",
                            name: "recipient-{first.id}",
                            "aria-label": "Move details to {t.description}",
                            checked: recipients.read().get(&first.id) == Some(&t.id),
                            disabled,
                            onchange: {
                                let key = first.id.clone();
                                let id = t.id.clone();
                                move |_| { recipients.write().insert(key.clone(), id.clone()); }
                            }
                        }
                        "Move details here"
                    }
                }
            }
        }
    }
}

#[component]
fn DuplicateRow(
    transaction: TransactionResponse,
    category: Option<String>,
    selected: Signal<HashSet<String>>,
    group_id: String,
    recipients: Signal<HashMap<String, String>>,
    disabled: bool,
) -> Element {
    let mut recipients = recipients;
    let mut selected = selected;
    let id = transaction.id.clone();
    let ticked = selected.read().contains(&id);
    let date = transaction.date.split('T').next().unwrap_or_default();
    let origin = if transaction.source_ref.is_some() {
        "imported"
    } else {
        "entered by hand"
    };
    rsx! {
        label { class: if disabled { "flex gap-3 items-start py-1.5" } else { "flex gap-3 items-start py-1.5 cursor-pointer" },
            input {
                r#type: "checkbox",
                class: "checkbox checkbox-sm checkbox-error mt-0.5",
                "aria-label": "Remove {transaction.description}",
                checked: ticked,
                disabled,
                onchange: move |e| {
                    recipients.write().remove(&group_id);
                    if e.checked() {
                        selected.write().insert(id.clone());
                    } else {
                        selected.write().remove(&id);
                    }
                },
            }
            div { class: "min-w-0 flex-1",
                div { class: if ticked { "break-words line-through opacity-60" } else { "break-words" },
                    "{transaction.description}"
                }
                div { class: "text-xs opacity-60 flex flex-wrap gap-x-2",
                    span { class: "font-mono", "{date}" }
                    span { "{origin}" }
                    if let Some(category) = category {
                        span { "{category}" }
                    }
                    if let Some(notes) = transaction.notes.as_deref() {
                        span { class: "italic break-words min-w-0", "{notes}" }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(ids: &[&str], exact: bool) -> DuplicateTransactionGroup {
        DuplicateTransactionGroup {
            exact,
            revisions: Default::default(),
            transactions: ids
                .iter()
                .map(|id| TransactionResponse {
                    id: id.to_string(),
                    account_id: "account".into(),
                    date: "2026-05-03T00:00:00Z".into(),
                    amount_minor: -500,
                    currency: "EUR".into(),
                    description: "Lunch".into(),
                    category_id: None,
                    notes: None,
                    source_ref: None,
                    raw_bank_category: None,
                    is_split: false,
                    source_snapshot_id: None,
                    created_at: String::new(),
                    updated_at: String::new(),
                })
                .collect(),
        }
    }

    #[test]
    fn only_certain_groups_are_ticked_and_every_group_keeps_one() {
        let groups = [group(&["a", "b", "c"], true), group(&["d", "e"], false)];
        let mut selected = preselected(&groups);
        assert_eq!(selected, HashSet::from(["b".into(), "c".into()]));

        selected.insert("a".into());
        selected.insert("d".into());
        let mut recipients = HashMap::new();
        assert!(merges(&groups, &selected, &recipients, 0).is_none());
        selected.remove("a");
        selected.remove("b");
        assert!(merges(&groups, &selected, &recipients, 0).is_none());
        recipients.insert("a".into(), "c".into());
        assert!(merges(&groups, &selected, &recipients, 0).is_none());
        recipients.insert("a".into(), "b".into());
        let list = merges(&groups, &selected, &recipients, 3).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].keep_id, "b");
        assert_eq!(list[0].remove_ids, ["c"]);
        assert_eq!(list[0].days, 3);
        assert_eq!(list[1].keep_id, "e");
        assert_eq!(list[1].remove_ids, ["d"]);
    }
}
