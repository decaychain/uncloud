//! Dialog that finds payments recorded twice and removes the extra entries.

use std::collections::HashSet;

use dioxus::prelude::*;
use uncloud_common::{
    AccountResponse, DuplicateTransactionGroup, DuplicateTransactionsResponse,
    FinanceCategoryResponse, TransactionMerge, TransactionResponse,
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

/// The oldest entry of a group that is not ticked takes over from the others.
fn merges(
    groups: &[DuplicateTransactionGroup],
    selected: &HashSet<String>,
) -> Vec<TransactionMerge> {
    groups
        .iter()
        .filter_map(|group| {
            let (remove, keep): (Vec<_>, Vec<_>) = group
                .transactions
                .iter()
                .map(|t| t.id.clone())
                .partition(|id| selected.contains(id));
            let keep_id = keep.into_iter().next()?;
            (!remove.is_empty()).then_some(TransactionMerge {
                keep_id,
                remove_ids: remove,
            })
        })
        .collect()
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

    let scope = accounts
        .iter()
        .find(|a| a.id == account)
        .map_or("all accounts".to_string(), |a| format!("\"{}\"", a.name));

    use_effect(move || {
        let days = if nearby() { NEARBY_DAYS } else { 0 };
        let ticket = search();
        let account = account.clone();
        spawn(async move {
            let result = use_finance::find_duplicates(Some(&account), days).await;
            // Another search was started meanwhile.
            if *search.peek() != ticket || *nearby.peek() != (days > 0) {
                return;
            }
            match result {
                Ok(answer) => {
                    selected.set(preselected(&answer.groups));
                    found.set(Some(answer));
                }
                Err(e) => error.set(Some(e)),
            }
        });
    });

    let mut start_search = move || {
        found.set(None);
        error.set(None);
        selected.write().clear();
    };

    let count = selected().len();
    let remove = move |_| {
        let list = found
            .peek()
            .as_ref()
            .map(|answer| merges(&answer.groups, &selected.peek()))
            .unwrap_or_default();
        removing.set(true);
        spawn(async move {
            let result = use_finance::merge_transactions(list).await;
            removing.set(false);
            start_search();
            match result {
                Ok(count) => {
                    removed.set(Some(count));
                    on_removed.call(());
                }
                Err(e) => error.set(Some(e)),
            }
            search += 1;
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
                            start_search();
                            removed.set(None);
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
                            if answer.total > answer.groups.len() as u64 {
                                p { class: "text-sm opacity-70",
                                    "The newest {answer.groups.len()} of {answer.total} are shown. The others follow when these are done."
                                }
                            }
                            for group in answer.groups {
                                DuplicateGroupCard {
                                    key: "{group.transactions[0].id}",
                                    group: group.clone(),
                                    accounts: accounts.clone(),
                                    categories: categories.clone(),
                                    selected,
                                    disabled: removing(),
                                }
                            }
                        },
                    }
                }
                p { class: "text-xs opacity-60 mt-3",
                    "The entry that stays takes over category, notes and settlement links. Removed entries cannot be restored, and importing the same bank rows again skips them."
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
                        disabled: count == 0 || removing(),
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
    disabled: bool,
) -> Element {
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
                    // One entry of every group has to stay.
                    disabled: disabled || (staying == 1 && !selected.read().contains(&t.id)),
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
    disabled: bool,
) -> Element {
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
        // A group without a remaining entry is left alone.
        let list = merges(&groups, &selected);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].keep_id, "e");
        assert_eq!(list[0].remove_ids, ["d"]);
    }
}
