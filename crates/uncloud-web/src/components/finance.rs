//! Finance tracker — foundation UI (v0).
//!
//! Single page with three internal tabs: Transactions, Accounts, Categories.
//! Deliberately primitive: DaisyUI tables + modal forms. Per-currency
//! totals shown on Accounts. CSV import wired through the Transactions tab.

use std::collections::{BTreeMap, HashMap};

use dioxus::prelude::*;
use uncloud_common::{
    AccountResponse, BalanceSnapshotResponse, CategorySummaryResponse, CreateAccountRequest,
    CreateFinanceCategoryRequest, CreateFinanceSettlementRequest, CreateSettlementEntryRequest,
    CreateTransactionRequest, FinanceCategoryResponse, FinanceRuleRequest, FinanceRuleResponse,
    FinanceSettlementDetailResponse, FinanceSettlementResponse, ImportCsvResponse,
    ImportRunResponse, ImportSchemaResponse, ReconcilePreviewResponse, ReconcileRequest,
    SettlementEntryResponse, TestRuleMatch, TestRuleRequest, TestRuleResponse,
    TransactionListResponse, TransactionResponse, UpdateAccountRequest,
    UpdateFinanceCategoryRequest, UpdateFinanceSettlementRequest, UpdateTransactionRequest,
};
use wasm_bindgen::JsCast;

use crate::components::confirm_dialog::ConfirmDialog;
use crate::components::finance_duplicates::DuplicatesModal;
use crate::components::icons::{IconChevronLeft, IconGripVertical, IconMoreVertical, IconPlus};
use crate::components::scroll_sentinel::ScrollSentinel;
use crate::finance_summary::{
    category_children, category_effective_roots, category_has_children, category_label,
    category_options, summarize, BreakdownRow, CurrencySummary,
};
use crate::hooks::use_drag_cleanup::{release_pointer, use_drag_cleanup};
use crate::hooks::use_finance;
use crate::local_time;
use crate::money::{format_money, format_money_input, parse_money};
use crate::router::Route;

fn finance_shell(body: Element) -> Element {
    rsx! {
        div { class: "p-4 lg:p-6 max-w-6xl mx-auto",
            {body}
        }
    }
}

#[component]
pub fn FinanceTransactionsPage() -> Element {
    // Transactions span the full available width — the table benefits
    // from horizontal real estate; the other finance views keep the
    // narrower max-w-6xl from `finance_shell`.
    rsx! {
        div { class: "w-full min-w-0",
            TransactionsTab {}
        }
    }
}

#[component]
pub fn FinanceAccountsPage() -> Element {
    finance_shell(rsx! { AccountsTab {} })
}

#[component]
pub fn FinanceCategoriesPage() -> Element {
    finance_shell(rsx! { CategoriesTab {} })
}

#[component]
pub fn FinanceSettlementsPage(selected_id: Option<String>) -> Element {
    // Full width like the transactions view — the two-pane layout benefits
    // from the horizontal real estate.
    rsx! {
        div { class: "w-full min-w-0",
            SettlementsView { selected_id }
        }
    }
}

#[component]
pub fn FinanceSchemasPage() -> Element {
    finance_shell(rsx! { SchemasTab {} })
}

#[component]
pub fn FinanceImportsPage() -> Element {
    finance_shell(rsx! { ImportsTab {} })
}

#[component]
pub fn FinanceRulesPage() -> Element {
    finance_shell(rsx! { RulesTab {} })
}

const DATE_PRESETS: [(&str, &str); 6] = [
    ("this_month", "This month"),
    ("last_month", "Last month"),
    ("last_30_days", "Last 30 days"),
    ("this_year", "This year"),
    ("last_year", "Last year"),
    ("all_time", "All time"),
];

/// `(from, to)` for a preset, empty for "no limit on that side".
fn date_range_for_preset(preset: &str) -> (String, String) {
    match preset {
        "this_month" => local_time::month(0),
        "last_month" => local_time::month(-1),
        "this_year" => local_time::year(0),
        "last_year" => local_time::year(-1),
        "last_30_days" => (local_time::days_ago(29), local_time::today()),
        _ => (String::new(), String::new()),
    }
}

/// DaisyUI menus stay open as long as something inside has the focus.
fn close_menu() {
    let active = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.active_element());
    if let Some(element) = active.and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) {
        let _ = element.blur();
    }
}

/// Numbers the requests of one kind, so an answer that a newer request has
/// overtaken can be dropped.
#[derive(Clone, Copy)]
struct Latest(CopyValue<u32>);

fn use_latest() -> Latest {
    Latest(use_hook(|| CopyValue::new(0)))
}

impl Latest {
    fn start(mut self) -> u32 {
        *self.0.write() += 1;
        *self.0.peek()
    }

    fn is(self, ticket: u32) -> bool {
        *self.0.peek() == ticket
    }
}

/// Balances by account id. An account whose balance failed to load is missing.
async fn load_balances(accounts: &[AccountResponse]) -> HashMap<String, i64> {
    let requests = accounts
        .iter()
        .map(|a| async move { (a.id.clone(), use_finance::account_balance(&a.id).await) });
    futures::future::join_all(requests)
        .await
        .into_iter()
        .filter_map(|(id, balance)| Some((id, balance.ok()?.balance_minor)))
        .collect()
}

/// The loaded categories and those just created in a form. The loaded ones can
/// arrive while the form is already open.
fn with_created(
    categories: &[FinanceCategoryResponse],
    created: &[FinanceCategoryResponse],
) -> Vec<FinanceCategoryResponse> {
    let mut all = categories.to_vec();
    for category in created {
        if !all.iter().any(|c| c.id == category.id) {
            all.push(category.clone());
        }
    }
    all
}

fn balance_text(balances: &HashMap<String, i64>, account: &AccountResponse) -> String {
    match balances.get(&account.id) {
        Some(balance) => format_money(*balance, &account.currency),
        None => "\u{2014}".into(),
    }
}

/// What to delete: its id and how to name it in the question.
type DeleteTarget = Signal<Option<(String, String)>>;

// ─────────────────────────────────────────────────────────────────────────
// Accounts tab
// ─────────────────────────────────────────────────────────────────────────

#[component]
fn AccountsTab() -> Element {
    let mut accounts: Signal<Vec<AccountResponse>> = use_signal(Vec::new);
    let mut balances: Signal<HashMap<String, i64>> = use_signal(HashMap::new);
    let mut loading = use_signal(|| true);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut refresh = use_signal(|| 0u32);
    let mut show_create = use_signal(|| false);
    let mut edit_target: Signal<Option<AccountResponse>> = use_signal(|| None);
    let mut delete_target: DeleteTarget = use_signal(|| None);
    let latest = use_latest();
    let mut reconcile_target: Signal<Option<AccountResponse>> = use_signal(|| None);

    use_effect(move || {
        let _ = refresh();
        let ticket = latest.start();
        spawn(async move {
            loading.set(true);
            let result = match use_finance::list_accounts().await {
                Ok(list) => {
                    let balances = load_balances(&list).await;
                    Ok((list, balances))
                }
                Err(e) => Err(e),
            };
            if !latest.is(ticket) {
                return;
            }
            match result {
                Ok((list, loaded)) => {
                    error.set((loaded.len() < list.len()).then(|| {
                        "Some balances could not be loaded, so the totals are incomplete".into()
                    }));
                    balances.set(loaded);
                    accounts.set(list);
                }
                Err(e) => error.set(Some(e)),
            }
            loading.set(false);
        });
    });

    // Alphabetical, so the totals keep their places when the page reloads.
    let mut totals: BTreeMap<String, i64> = BTreeMap::new();
    for a in accounts().iter().filter(|a| a.archived_at.is_none()) {
        if let Some(balance) = balances().get(&a.id) {
            *totals.entry(a.currency.clone()).or_default() += balance;
        }
    }

    rsx! {
        div { class: "flex justify-between items-center mb-4",
            h2 { class: "text-xl font-semibold", "Accounts" }
            button {
                class: "btn btn-primary btn-sm",
                onclick: move |_| show_create.set(true),
                "Add account"
            }
        }

        if !totals.is_empty() {
            div { class: "card bg-base-200 mb-4",
                div { class: "card-body py-3",
                    div { class: "text-sm font-medium opacity-70", "Net per currency" }
                    div { class: "flex flex-wrap gap-4 mt-1",
                        {totals.iter().map(|(cur, amt)| rsx! {
                            div { key: "{cur}", class: "text-lg font-mono",
                                "{format_money(*amt, cur)}"
                            }
                        })}
                    }
                }
            }
        }

        if let Some(e) = error() {
            div { class: "alert alert-error mb-3", "{e}" }
        }
        if loading() && accounts().is_empty() {
            div { class: "flex justify-center py-8", span { class: "loading loading-spinner loading-lg" } }
        } else if accounts().is_empty() {
            div { class: "text-center py-10 opacity-60",
                p { "No accounts yet." }
                p { class: "text-sm mt-2", "Add an account to start tracking transactions." }
            }
        } else {
            div { class: "overflow-x-auto",
                table { class: "table table-sm w-full",
                    thead {
                        tr {
                            th { "Name" }
                            th { class: "hidden sm:table-cell", "Type" }
                            th { class: "hidden sm:table-cell", "Currency" }
                            th { class: "hidden sm:table-cell text-right", "Balance" }
                            th { "" }
                        }
                    }
                    tbody {
                        {accounts().iter().map(|a| {
                            let a_edit = a.clone();
                            let a_recon = a.clone();
                            let a_id = a.id.clone();
                            let balance = balance_text(&balances(), a);
                            let a_name = a.name.clone();
                            let archived = a.archived_at.is_some();
                            rsx! {
                                tr { key: "{a.id}", class: if archived { "opacity-50" } else { "" },
                                    td {
                                        "{a.name}"
                                        if archived { span { class: "badge badge-ghost ml-2 text-xs", "archived" } }
                                            div { class: "sm:hidden font-mono", "{balance}" }
                                    }
                                    td { class: "hidden sm:table-cell", {account_type_label(&a.account_type)} }
                                    td { class: "hidden sm:table-cell", "{a.currency}" }
                                    td { class: "hidden sm:table-cell text-right font-mono whitespace-nowrap", "{balance}" }
                                    td { class: "text-right whitespace-nowrap",
                                        if !archived {
                                            button {
                                                class: "btn btn-ghost btn-xs",
                                                onclick: move |_| reconcile_target.set(Some(a_recon.clone())),
                                                "Reconcile"
                                            }
                                        }
                                        button {
                                            class: "btn btn-ghost btn-xs",
                                            onclick: move |_| edit_target.set(Some(a_edit.clone())),
                                            "Edit"
                                        }
                                        button {
                                            class: "btn btn-ghost btn-xs text-error",
                                            onclick: move |_| delete_target.set(Some((a_id.clone(), a_name.clone()))),
                                            "Delete"
                                        }
                                    }
                                }
                            }
                        })}
                    }
                }
            }
        }

        if let Some((id, name)) = delete_target() {
            ConfirmDialog {
                title: "Delete account?",
                text: format!("\"{name}\" will be deleted."),
                confirm: "Delete",
                on_confirm: move |_| {
                    let id = id.clone();
                    spawn(async move {
                        match use_finance::delete_account(&id).await {
                            Ok(_) => refresh += 1,
                            Err(e) => error.set(Some(e)),
                        }
                    });
                },
                on_close: move |_| delete_target.set(None),
            }
        }
        if show_create() {
            AccountFormModal {
                initial: None,
                on_close: move |_| show_create.set(false),
                on_saved: move |_| { show_create.set(false); refresh += 1; },
            }
        }
        if let Some(a) = edit_target() {
            AccountFormModal {
                key: "{a.id}",
                initial: Some(a.clone()),
                on_close: move |_| edit_target.set(None),
                on_saved: move |_| { edit_target.set(None); refresh += 1; },
            }
        }
        if let Some(a) = reconcile_target() {
            ReconcileModal {
                key: "{a.id}",
                account: a.clone(),
                on_changed: move |_| refresh += 1,
                on_close: move |_| reconcile_target.set(None),
                on_done: move |_| { reconcile_target.set(None); refresh += 1; },
            }
        }
    }
}

const ACCOUNT_TYPES: [(&str, &str); 5] = [
    ("checking", "Checking"),
    ("savings", "Savings"),
    ("credit_card", "Credit card"),
    ("cash", "Cash"),
    ("other", "Other"),
];

fn account_type_label(value: &str) -> String {
    ACCOUNT_TYPES
        .iter()
        .find(|(id, _)| *id == value)
        .map_or(value, |(_, label)| label)
        .to_string()
}

#[component]
fn AccountFormModal(
    initial: Option<AccountResponse>,
    on_close: EventHandler<()>,
    on_saved: EventHandler<()>,
) -> Element {
    let editing = initial.is_some();
    let mut name = use_signal(|| initial.as_ref().map(|a| a.name.clone()).unwrap_or_default());
    let mut account_type = use_signal(|| {
        initial
            .as_ref()
            .map(|a| a.account_type.clone())
            .unwrap_or_else(|| "checking".to_string())
    });
    let mut currency = use_signal(|| {
        initial
            .as_ref()
            .map(|a| a.currency.clone())
            .unwrap_or_else(|| "EUR".to_string())
    });
    let mut opening = use_signal(|| {
        initial
            .as_ref()
            .map(|a| format_money_input(a.opening_balance_minor))
            .unwrap_or_else(|| "0.00".to_string())
    });
    let mut archived = use_signal(|| {
        initial
            .as_ref()
            .map(|a| a.archived_at.is_some())
            .unwrap_or(false)
    });
    let mut iban = use_signal(|| {
        initial
            .as_ref()
            .and_then(|a| a.iban.clone())
            .unwrap_or_default()
    });
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut saving = use_signal(|| false);
    let initial_id = initial.as_ref().map(|a| a.id.clone());
    let editing_locked_currency = editing;

    rsx! {
        div { class: "modal modal-open",
            div { class: "modal-box max-w-md",
                h3 { class: "font-bold text-lg mb-3",
                    if editing { "Edit account" } else { "Add account" }
                }
                if let Some(e) = error() {
                    div { class: "alert alert-error mb-3 text-sm", "{e}" }
                }
                div { class: "form-control",
                    label { class: "label", span { class: "label-text", "Name" } }
                    input {
                        class: "input input-bordered",
                        value: "{name}",
                        oninput: move |e| name.set(e.value()),
                    }
                }
                div { class: "form-control mt-2",
                    label { class: "label", span { class: "label-text", "Type" } }
                    select {
                        class: "select select-bordered",

                        onchange: move |e| account_type.set(e.value()),
                        for (id, label) in ACCOUNT_TYPES {
                            option { key: "{id}", value: id, selected: account_type() == id, {label} }
                        }
                    }
                }
                div { class: "form-control mt-2",
                    label { class: "label",
                        span { class: "label-text", "Currency (ISO 4217)" }
                        if editing_locked_currency {
                            span { class: "label-text-alt opacity-60", "locked after creation" }
                        }
                    }
                    input {
                        class: "input input-bordered uppercase",
                        value: "{currency}",
                        disabled: editing_locked_currency,
                        maxlength: 3,
                        oninput: move |e| currency.set(e.value().to_uppercase()),
                    }
                }
                div { class: "form-control mt-2",
                    label { class: "label",
                        span { class: "label-text", "Opening balance" }
                        span { class: "label-text-alt opacity-60", "{currency}" }
                    }
                    input {
                        class: "input input-bordered",
                        value: "{opening}",
                        oninput: move |e| opening.set(e.value()),
                    }
                }
                div { class: "form-control mt-2",
                    label { class: "label",
                        span { class: "label-text", "IBAN" }
                        span { class: "label-text-alt opacity-60", "optional, drives CSV auto-match" }
                    }
                    input {
                        class: "input input-bordered uppercase",
                        value: "{iban}",
                        placeholder: "DE12 …",
                        oninput: move |e| iban.set(e.value().to_uppercase()),
                    }
                }
                if editing {
                    div { class: "form-control mt-3",
                        label { class: "label cursor-pointer justify-start gap-2",
                            input {
                                r#type: "checkbox",
                                class: "checkbox checkbox-sm",
                                checked: archived(),
                                onchange: move |e| archived.set(e.checked()),
                            }
                            span { class: "label-text", "Archived" }
                        }
                    }
                }
                div { class: "modal-action",
                    button { class: "btn btn-ghost", onclick: move |_| on_close.call(()), "Cancel" }
                    button {
                        class: "btn btn-primary",
                        disabled: saving(),
                        onclick: move |_| {
                            let id_opt = initial_id.clone();
                            spawn(async move {
                                error.set(None);
                                saving.set(true);
                                let opening_minor = match parse_money(&opening()) {
                                    Ok(v) => v,
                                    Err(e) => { error.set(Some(e)); saving.set(false); return; }
                                };
                                let iban_clean = iban().trim().to_string();
                                let iban_opt = if iban_clean.is_empty() { None } else { Some(iban_clean) };
                                let result = if let Some(id) = id_opt {
                                    let req = UpdateAccountRequest {
                                        name: Some(name()),
                                        account_type: Some(account_type()),
                                        opening_balance_minor: Some(opening_minor),
                                        archived: Some(archived()),
                                        iban: Some(Some(iban_opt.unwrap_or_default())),
                                    };
                                    use_finance::update_account(&id, &req).await.map(|_| ())
                                } else {
                                    let req = CreateAccountRequest {
                                        name: name(),
                                        account_type: account_type(),
                                        currency: currency(),
                                        opening_balance_minor: opening_minor,
                                        iban: iban_opt,
                                    };
                                    use_finance::create_account(&req).await.map(|_| ())
                                };
                                match result {
                                    Ok(_) => on_saved.call(()),
                                    Err(e) => { error.set(Some(e)); saving.set(false); }
                                }
                            });
                        },
                        if saving() { "Saving…" } else { "Save" }
                    }
                }
            }
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Categories tab
// ─────────────────────────────────────────────────────────────────────────

#[derive(Clone, PartialEq)]
enum CategoryDropTarget {
    Root,
    Parent(String),
}

fn can_drop_category_on_root(categories: &[FinanceCategoryResponse], dragged_id: &str) -> bool {
    categories
        .iter()
        .find(|c| c.id == dragged_id)
        .and_then(|c| c.parent_id.as_ref())
        .is_some()
}

fn can_drop_category_on_parent(
    categories: &[FinanceCategoryResponse],
    dragged_id: &str,
    parent_id: &str,
) -> bool {
    if dragged_id == parent_id || category_has_children(categories, dragged_id) {
        return false;
    }
    let Some(dragged) = categories.iter().find(|c| c.id == dragged_id) else {
        return false;
    };
    if dragged.parent_id.as_deref() == Some(parent_id) {
        return false;
    }
    categories
        .iter()
        .find(|c| c.id == parent_id)
        .map(|parent| parent.parent_id.is_none())
        .unwrap_or(false)
}

fn render_category_row(
    category: FinanceCategoryResponse,
    depth: usize,
    child_count: usize,
    all_categories: Vec<FinanceCategoryResponse>,
    mut drag_category_id: Signal<Option<String>>,
    mut drop_target: Signal<Option<CategoryDropTarget>>,
    mut edit_target: Signal<Option<FinanceCategoryResponse>>,
    mut delete_target: DeleteTarget,
) -> Element {
    let candidate_parent_id = category
        .parent_id
        .clone()
        .unwrap_or_else(|| category.id.clone());
    let is_dragging = drag_category_id.read().as_ref() == Some(&category.id);
    let is_drop_parent = matches!(
        drop_target.read().as_ref(),
        Some(CategoryDropTarget::Parent(id)) if id == &candidate_parent_id
    ) && category.parent_id.is_none();
    let row_base = if depth == 0 {
        "grid grid-cols-[auto_minmax(0,1fr)_auto] items-center gap-2 rounded-lg border px-2 py-2 transition-colors group"
    } else {
        "grid grid-cols-[auto_minmax(0,1fr)_auto] items-center gap-2 rounded-lg border px-2 py-1.5 transition-colors group"
    };
    let row_class = if is_dragging {
        format!("{row_base} border-transparent bg-base-200/60 opacity-30 pointer-events-none")
    } else if is_drop_parent {
        format!("{row_base} border-primary bg-primary/10 ring-1 ring-primary/30")
    } else {
        format!("{row_base} border-transparent hover:border-base-300 hover:bg-base-200/70")
    };
    let name_class = if depth == 0 {
        "font-medium truncate"
    } else {
        "truncate text-sm"
    };
    let c_edit = category.clone();
    let c_delete = (category.id.clone(), category.name.clone());
    let target_categories = all_categories.clone();
    let target_id = candidate_parent_id.clone();
    let drag_id_for_handle = category.id.clone();

    rsx! {
        div {
            key: "{category.id}",
            class: "{row_class}",
            onpointerenter: move |_| {
                let Some(dragged_id) = drag_category_id.peek().clone() else {
                    return;
                };
                if can_drop_category_on_parent(&target_categories, &dragged_id, &target_id) {
                    drop_target.set(Some(CategoryDropTarget::Parent(target_id.clone())));
                } else {
                    drop_target.set(None);
                }
            },
            span {
                class: "cursor-grab active:cursor-grabbing opacity-30 hover:opacity-70 shrink-0",
                style: "touch-action: none;",
                title: "Drag category",
                onpointerdown: move |e: Event<PointerData>| {
                    e.stop_propagation();
                    e.prevent_default();
                    release_pointer(&e);
                    drag_category_id.set(Some(drag_id_for_handle.clone()));
                    drop_target.set(None);
                },
                IconGripVertical {
                    class: "w-4 h-4".to_string()
                }
            }
            div { class: "min-w-0 flex items-center gap-2",
                span { class: "{name_class}", "{category.name}" }
                if child_count > 0 {
                    span {
                        class: "badge badge-ghost badge-sm shrink-0",
                        title: "Subcategories",
                        "{child_count}"
                    }
                }
            }
            div { class: "flex items-center gap-1 justify-end",
                button {
                    class: "btn btn-ghost btn-xs",
                    onclick: move |_| edit_target.set(Some(c_edit.clone())),
                    "Edit"
                }
                button {
                    class: "btn btn-ghost btn-xs text-error",
                    onclick: move |_| delete_target.set(Some(c_delete.clone())),
                    "Delete"
                }
            }
        }
    }
}

#[component]
fn CategoriesTab() -> Element {
    let mut categories: Signal<Vec<FinanceCategoryResponse>> = use_signal(Vec::new);
    let mut loading = use_signal(|| true);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut refresh = use_signal(|| 0u32);
    let mut show_create = use_signal(|| false);
    let mut edit_target: Signal<Option<FinanceCategoryResponse>> = use_signal(|| None);
    let mut drag_category_id: Signal<Option<String>> = use_signal(|| None);
    let mut drop_target: Signal<Option<CategoryDropTarget>> = use_signal(|| None);
    let mut moving_category: Signal<Option<String>> = use_signal(|| None);
    let mut delete_target: DeleteTarget = use_signal(|| None);
    use_drag_cleanup(move || {
        if drag_category_id.peek().is_some() {
            drag_category_id.set(None);
            drop_target.set(None);
        }
    });

    use_effect(move || {
        let _ = refresh();
        spawn(async move {
            loading.set(true);
            match use_finance::list_categories().await {
                Ok(list) => {
                    categories.set(list);
                    error.set(None);
                }
                Err(e) => error.set(Some(e)),
            }
            loading.set(false);
        });
    });

    let mut finish_category_drop = move || {
        let dragged_id = drag_category_id.peek().clone();
        let target = drop_target.peek().clone();
        drag_category_id.set(None);
        drop_target.set(None);
        if moving_category.peek().is_some() {
            return;
        }
        let (Some(dragged_id), Some(target)) = (dragged_id, target) else {
            return;
        };
        let previous = categories.peek().clone();
        let new_parent_id = match target {
            CategoryDropTarget::Root => {
                if !can_drop_category_on_root(&previous, &dragged_id) {
                    return;
                }
                None
            }
            CategoryDropTarget::Parent(parent_id) => {
                if !can_drop_category_on_parent(&previous, &dragged_id, &parent_id) {
                    return;
                }
                Some(parent_id)
            }
        };
        let Some(current) = previous.iter().find(|c| c.id == dragged_id) else {
            return;
        };
        if current.parent_id == new_parent_id {
            return;
        }

        let mut optimistic = previous.clone();
        if let Some(cat) = optimistic.iter_mut().find(|c| c.id == dragged_id) {
            cat.parent_id = new_parent_id.clone();
        }
        categories.set(optimistic);
        moving_category.set(Some(dragged_id.clone()));
        error.set(None);
        let req = UpdateFinanceCategoryRequest {
            name: None,
            parent_id: Some(new_parent_id.unwrap_or_default()),
            colour: None,
        };
        spawn(async move {
            if let Err(e) = use_finance::update_category(&dragged_id, &req).await {
                categories.set(previous);
                error.set(Some(e));
            }
            moving_category.set(None);
        });
    };

    let all_categories = categories();
    let roots = category_effective_roots(&all_categories);
    let can_promote_dragged = drag_category_id
        .read()
        .as_ref()
        .map(|id| can_drop_category_on_root(&all_categories, id))
        .unwrap_or(false);
    let root_is_target = matches!(drop_target.read().as_ref(), Some(CategoryDropTarget::Root));
    let root_class = if root_is_target {
        "mb-2 rounded-lg border border-primary bg-primary/10 px-3 py-2 text-xs font-semibold uppercase text-primary"
    } else if can_promote_dragged {
        "mb-2 rounded-lg border border-dashed border-base-300 bg-base-100 px-3 py-2 text-xs font-semibold uppercase text-base-content/60"
    } else {
        "mb-2 px-3 py-2 text-xs font-semibold uppercase text-base-content/50"
    };

    rsx! {
        div { class: "flex justify-between items-center mb-4",
            h2 { class: "text-xl font-semibold", "Categories" }
            button {
                class: "btn btn-primary btn-sm",
                onclick: move |_| show_create.set(true),
                "Add category"
            }
        }
        if let Some(e) = error() {
            div { class: "alert alert-error mb-3", "{e}" }
        }
        if loading() && categories().is_empty() {
            div { class: "flex justify-center py-8", span { class: "loading loading-spinner loading-lg" } }
        } else if categories().is_empty() {
            div { class: "text-center py-10 opacity-60",
                p { "No categories yet." }
                p { class: "text-sm mt-2", "Categories are reused across transactions and pending settlements." }
            }
        } else {
            div {
                class: "space-y-2",
                onpointerup: move |_| finish_category_drop(),
                onpointercancel: move |_| {
                    drag_category_id.set(None);
                    drop_target.set(None);
                },
                div {
                    class: "{root_class}",
                    onpointerenter: move |_| {
                        let Some(dragged_id) = drag_category_id.peek().clone() else {
                            return;
                        };
                        if can_drop_category_on_root(&categories.peek(), &dragged_id) {
                            drop_target.set(Some(CategoryDropTarget::Root));
                        } else {
                            drop_target.set(None);
                        }
                    },
                    "Top level"
                }
                {roots.iter().map(|parent| {
                    let children = category_children(&all_categories, &parent.id);
                    let parent_row = render_category_row(
                        parent.clone(),
                        0,
                        children.len(),
                        all_categories.clone(),
                        drag_category_id,
                        drop_target,
                        edit_target,
                            delete_target,
                        );
                    rsx! {
                        div { key: "{parent.id}", class: "space-y-1",
                            {parent_row}
                            if !children.is_empty() {
                                div { class: "ml-5 border-l border-base-300/70 pl-4 space-y-1",
                                    {children.iter().map(|child| {
                                        let child_row = render_category_row(
                                            child.clone(),
                                            1,
                                            0,
                                            all_categories.clone(),
                                            drag_category_id,
                                            drop_target,
                                            edit_target,
                                                delete_target,
                                            );
                                        rsx! { {child_row} }
                                    })}
                                }
                            }
                        }
                    }
                })}
            }
        }
        if let Some((id, name)) = delete_target() {
            ConfirmDialog {
                title: "Delete category?",
                text: format!("Transactions and settlements in \"{name}\" become uncategorized, its subcategories move to the top level, and its rules are deleted."),
                confirm: "Delete",
                on_confirm: move |_| {
                    let id = id.clone();
                    spawn(async move {
                        match use_finance::delete_category(&id).await {
                            Ok(_) => refresh += 1,
                            Err(e) => error.set(Some(e)),
                        }
                    });
                },
                on_close: move |_| delete_target.set(None),
            }
        }
        if show_create() {
            CategoryFormModal {
                initial: None,
                categories: categories(),
                on_close: move |_| show_create.set(false),
                on_saved: move |_| { show_create.set(false); refresh += 1; },
            }
        }
        if let Some(c) = edit_target() {
            CategoryFormModal {
                key: "{c.id}",
                initial: Some(c.clone()),
                categories: categories(),
                on_close: move |_| edit_target.set(None),
                on_saved: move |_| { edit_target.set(None); refresh += 1; },
            }
        }
    }
}

#[component]
fn CategoryFormModal(
    initial: Option<FinanceCategoryResponse>,
    categories: Vec<FinanceCategoryResponse>,
    on_close: EventHandler<()>,
    on_saved: EventHandler<()>,
) -> Element {
    let editing = initial.is_some();
    let mut name = use_signal(|| initial.as_ref().map(|c| c.name.clone()).unwrap_or_default());
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut saving = use_signal(|| false);
    let initial_id = initial.as_ref().map(|c| c.id.clone());
    let mut parent_id = use_signal(|| {
        initial
            .as_ref()
            .and_then(|c| c.parent_id.clone())
            .unwrap_or_default()
    });
    let has_children = initial_id
        .as_deref()
        .is_some_and(|id| category_has_children(&categories, id));
    let mut parents = category_effective_roots(&categories);
    parents.retain(|c| Some(&c.id) != initial_id.as_ref());
    parents.sort_by_key(|c| c.name.to_lowercase());

    rsx! {
        div { class: "modal modal-open",
            div { class: "modal-box max-w-md",
                h3 { class: "font-bold text-lg mb-3",
                    if editing { "Edit category" } else { "Add category" }
                }
                if let Some(e) = error() {
                    div { class: "alert alert-error mb-3 text-sm", "{e}" }
                }
                div { class: "form-control",
                    label { class: "label", span { class: "label-text", "Name" } }
                    input {
                        class: "input input-bordered",
                        value: "{name}",
                        oninput: move |e| name.set(e.value()),
                            }
                        }
                        div { class: "form-control mt-2",
                            label { class: "label", span { class: "label-text", "Part of" } }
                            select {
                                class: "select select-bordered",
                                disabled: has_children,
                                onchange: move |e| parent_id.set(e.value()),
                                option { value: "", selected: parent_id().is_empty(), "Top level" }
                                for c in parents {
                                    option { key: "{c.id}", value: "{c.id}", selected: parent_id() == c.id, "{c.name}" }
                                }
                            }
                            if has_children {
                                p { class: "mt-1 text-xs opacity-60",
                                    "A category with subcategories stays at the top level."
                                }
                            }
                        }
                div { class: "modal-action",
                    button { class: "btn btn-ghost", onclick: move |_| on_close.call(()), "Cancel" }
                    button {
                        class: "btn btn-primary",
                        disabled: saving(),
                        onclick: move |_| {
                            let id_opt = initial_id.clone();
                            spawn(async move {
                                error.set(None);
                                saving.set(true);
                                let result = if let Some(id) = id_opt {
                                    let req = UpdateFinanceCategoryRequest {
                                        name: Some(name()),
                                        parent_id: Some(parent_id()),
                                        colour: None,
                                    };
                                    use_finance::update_category(&id, &req).await.map(|_| ())
                                } else {
                                    let req = CreateFinanceCategoryRequest {
                                        name: name(),
                                        parent_id: Some(parent_id()).filter(|id| !id.is_empty()),
                                        colour: None,
                                    };
                                    use_finance::create_category(&req).await.map(|_| ())
                                };
                                match result {
                                    Ok(_) => on_saved.call(()),
                                    Err(e) => { error.set(Some(e)); saving.set(false); }
                                }
                            });
                        },
                        if saving() { "Saving…" } else { "Save" }
                    }
                }
            }
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Settlements tab
// ─────────────────────────────────────────────────────────────────────────

fn short_date(date: &str) -> String {
    date.split('T').next().unwrap_or(date).to_string()
}

fn settlement_direction_label(direction: &str) -> &'static str {
    match direction {
        "owed_by_me" => "You owe",
        _ => "Owed to you",
    }
}

fn settlement_direction_phrase(direction: &str, counterparty: &str) -> String {
    match direction {
        "owed_by_me" => format!("You owe {counterparty}"),
        _ => format!("{counterparty} owes you"),
    }
}

fn settlement_status_class(status: &str) -> &'static str {
    match status {
        "settled" => "badge badge-success badge-sm",
        "forgiven" => "badge badge-warning badge-sm",
        _ => "badge badge-primary badge-sm",
    }
}

fn settlement_group_summary(
    settlements: &[FinanceSettlementResponse],
) -> Vec<(String, String, String, i64)> {
    let mut grouped: HashMap<(String, String, String), i64> = HashMap::new();
    for settlement in settlements.iter().filter(|s| s.status == "open") {
        *grouped
            .entry((
                settlement.counterparty.clone(),
                settlement.direction.clone(),
                settlement.currency.clone(),
            ))
            .or_default() += settlement.outstanding_minor;
    }
    let mut items: Vec<_> = grouped
        .into_iter()
        .map(|((counterparty, direction, currency), amount)| {
            (counterparty, direction, currency, amount)
        })
        .collect();
    items.sort_by(|a, b| a.0.cmp(&b.0).then(a.2.cmp(&b.2)).then(a.1.cmp(&b.1)));
    items
}

fn entry_kind_label(kind: &str) -> &'static str {
    match kind {
        "forgiveness" => "Forgiven",
        "charge" => "Charge",
        _ => "Paid",
    }
}

fn entry_amount_class(kind: &str) -> &'static str {
    match kind {
        "forgiveness" => "font-mono text-warning",
        "charge" => "font-mono text-info",
        _ => "font-mono text-success",
    }
}

fn is_overdue(date: &str) -> bool {
    short_date(date) < local_time::today()
}

/// Two-pane view: settlement list on the left, detail (entries, totals,
/// notes) on the right. On mobile the panes become separate screens via
/// the `FinanceSettlements` / `FinanceSettlementDetail` routes.
#[component]
fn SettlementsView(selected_id: Option<String>) -> Element {
    let mut settlements: Signal<Vec<FinanceSettlementResponse>> = use_signal(Vec::new);
    let mut total: Signal<u64> = use_signal(|| 0);
    let mut categories: Signal<Vec<FinanceCategoryResponse>> = use_signal(Vec::new);
    let mut loading = use_signal(|| true);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut refresh = use_signal(|| 0u32);
    let mut status_filter: Signal<String> = use_signal(|| "open".to_string());
    let mut category_filter: Signal<String> = use_signal(String::new);
    let mut show_create = use_signal(|| false);
    let page_size = 200u32;
    let latest = use_latest();

    use_effect(move || {
        let _ = refresh();
        let _ = status_filter();
        let _ = category_filter();
        let ticket = latest.start();
        spawn(async move {
            loading.set(true);
            if let Ok(c) = use_finance::list_categories().await {
                categories.set(c);
            }
            let status = status_filter();
            let cat = category_filter();
            let cat_opt = if cat.is_empty() || cat == UNCATEGORIZED_FILTER {
                None
            } else {
                Some(cat.as_str())
            };
            let uncategorized = cat == UNCATEGORIZED_FILTER;
            let result = use_finance::list_settlements(
                Some(status.as_str()),
                cat_opt,
                uncategorized,
                page_size,
                0,
            )
            .await;
            if !latest.is(ticket) {
                return;
            }
            match result {
                Ok(resp) => {
                    settlements.set(resp.items);
                    total.set(resp.total);
                    error.set(None);
                }
                Err(e) => error.set(Some(e)),
            }
            loading.set(false);
        });
    });

    let has_selection = selected_id.is_some();
    let categories_for_forms = categories();
    let visible_count = settlements().len();

    rsx! {
        div { class: "flex flex-col gap-4 lg:flex-row lg:items-start",
            div {
                class: if has_selection {
                    "hidden w-full flex-col gap-3 lg:flex lg:w-1/3 lg:shrink-0"
                } else {
                    "flex w-full flex-col gap-3 lg:w-1/3 lg:shrink-0"
                },
                div { class: "flex items-start justify-between gap-3",
                    div {
                        h2 { class: "text-xl font-semibold", "Settlements" }
                        p { class: "text-sm opacity-70", "Informal IOUs, repayments, and write-offs." }
                    }
                    button {
                        class: "btn btn-primary btn-sm",
                        onclick: move |_| show_create.set(true),
                        IconPlus {}
                        span { "Add" }
                    }
                }

                if let Some(e) = error() {
                    div { class: "alert alert-error text-sm", "{e}" }
                }

                div { class: "tabs tabs-boxed w-fit",
                    button {
                        class: if status_filter() == "open" { "tab tab-active" } else { "tab" },
                        onclick: move |_| status_filter.set("open".into()),
                        "Open"
                    }
                    button {
                        class: if status_filter() == "settled" { "tab tab-active" } else { "tab" },
                        onclick: move |_| status_filter.set("settled".into()),
                        "Settled"
                    }
                    button {
                        class: if status_filter() == "forgiven" { "tab tab-active" } else { "tab" },
                        onclick: move |_| status_filter.set("forgiven".into()),
                        "Forgiven"
                    }
                    button {
                        class: if status_filter() == "all" { "tab tab-active" } else { "tab" },
                        onclick: move |_| status_filter.set("all".into()),
                        "All"
                    }
                }

                select {
                    class: "select select-bordered select-sm w-full",
                    onchange: move |e| category_filter.set(e.value()),
                    option { value: "", selected: category_filter() == "", "All categories" }
                    option { value: UNCATEGORIZED_FILTER, selected: category_filter() == UNCATEGORIZED_FILTER, "Uncategorized" }
                    for (id, label) in category_options(&categories_for_forms) {
                        option { key: "{id}", value: "{id}", selected: category_filter() == id, "{label}" }
                    }
                }

                if loading() && settlements().is_empty() {
                    div { class: "py-12 text-center opacity-60", "Loading settlements…" }
                } else if settlements().is_empty() {
                    div { class: "rounded-lg border border-dashed border-base-300 bg-base-100 p-6 text-center",
                        p { class: "font-medium", "No settlements in this view." }
                        p { class: "mt-1 text-sm opacity-70", "Add an IOU when money is owed outside normal account balances." }
                    }
                } else {
                    div { class: "space-y-2",
                        {settlements().iter().map(|settlement| {
                            let is_selected = selected_id.as_deref() == Some(settlement.id.as_str());
                            let status_class = settlement_status_class(&settlement.status);
                            let overdue = settlement.status == "open"
                                && settlement
                                    .next_payment_at
                                    .as_deref()
                                    .map(is_overdue)
                                    .unwrap_or(false);
                            let row_class = if is_selected {
                                "block rounded-lg border border-primary bg-base-200 p-3"
                            } else if overdue {
                                "block rounded-lg border border-warning bg-warning/10 p-3 transition-colors hover:bg-warning/20"
                            } else {
                                "block rounded-lg border border-base-300 bg-base-100 p-3 transition-colors hover:bg-base-200"
                            };
                            let category_name = settlement
                                .category_id
                                .as_deref()
                                .and_then(|cid| category_label(&categories_for_forms, cid));
                            let next_due = if settlement.status == "open" {
                                settlement
                                    .next_payment_at
                                    .as_deref()
                                    .map(|d| (short_date(d), is_overdue(d)))
                            } else {
                                None
                            };
                            let total_minor = settlement.amount_minor + settlement.charged_minor;
                            let progress = if total_minor > 0 {
                                ((settlement.paid_minor + settlement.forgiven_minor) * 100 / total_minor)
                                    .clamp(0, 100)
                            } else {
                                0
                            };
                            rsx! {
                                Link {
                                    key: "{settlement.id}",
                                    to: Route::FinanceSettlementDetail { id: settlement.id.clone() },
                                    class: "{row_class}",
                                    div { class: "flex items-start justify-between gap-2",
                                        div { class: "min-w-0",
                                            div { class: "truncate font-medium", "{settlement.description}" }
                                            div { class: "truncate text-sm opacity-70", "{settlement_direction_phrase(&settlement.direction, &settlement.counterparty)}" }
                                        }
                                        div { class: "shrink-0 text-right",
                                            div { class: "font-mono font-semibold", "{format_money(settlement.outstanding_minor, &settlement.currency)}" }
                                            span { class: "{status_class}", "{settlement.status}" }
                                        }
                                    }
                                    if category_name.is_some() || next_due.is_some() {
                                        div { class: "mt-1.5 flex flex-wrap items-center gap-1.5",
                                            if let Some(name) = category_name {
                                                span { class: "badge badge-outline badge-sm", "{name}" }
                                            }
                                            if let Some((due, overdue)) = next_due {
                                                span {
                                                    class: if overdue { "badge badge-error badge-sm" } else { "badge badge-ghost badge-sm" },
                                                    "Next payment {due}"
                                                }
                                            }
                                        }
                                    }
                                    progress {
                                        class: "progress progress-primary mt-2 h-1.5 w-full",
                                        value: "{progress}",
                                        max: "100",
                                    }
                                }
                            }
                        })}
                        div { class: "text-xs opacity-60", "Showing {visible_count} of {total()} settlement(s)" }
                    }
                }
            }

            div {
                class: if has_selection { "min-w-0 flex-1" } else { "hidden min-w-0 flex-1 lg:block" },
                if let Some(id) = selected_id.clone() {
                    SettlementDetailPane {
                        key: "{id}",
                        id: id.clone(),
                        categories: categories_for_forms.clone(),
                        refresh,
                    }
                } else {
                    SettlementsOverview { summary: settlement_group_summary(&settlements()) }
                }
            }
        }

        if show_create() {
            SettlementFormModal {
                initial: None,
                categories: categories_for_forms.clone(),
                on_close: move |_| show_create.set(false),
                on_saved: move |_| { show_create.set(false); refresh += 1; },
            }
        }
    }
}

#[component]
fn SettlementsOverview(summary: Vec<(String, String, String, i64)>) -> Element {
    rsx! {
        div { class: "rounded-lg border border-base-300 bg-base-100 p-6",
            if summary.is_empty() {
                div { class: "py-10 text-center opacity-60",
                    p { class: "font-medium", "Select a settlement" }
                    p { class: "mt-1 text-sm", "Its entries and balance will show up here." }
                }
            } else {
                h3 { class: "font-semibold", "Open balances" }
                div { class: "mt-3 grid gap-2 sm:grid-cols-2",
                    {summary.iter().map(|(counterparty, direction, currency, amount)| {
                        let label = settlement_direction_label(direction);
                        let amount_class = if direction == "owed_by_me" {
                            "font-mono font-semibold text-error"
                        } else {
                            "font-mono font-semibold text-success"
                        };
                        rsx! {
                            div {
                                key: "{counterparty}-{direction}-{currency}",
                                class: "rounded-lg border border-base-300 p-3",
                                div { class: "text-xs uppercase tracking-wide opacity-60", "{label}" }
                                div { class: "mt-1 flex items-center justify-between gap-3",
                                    span { class: "truncate font-medium", "{counterparty}" }
                                    span { class: "{amount_class}", "{format_money(*amount, currency)}" }
                                }
                            }
                        }
                    })}
                }
                p { class: "mt-4 text-sm opacity-60", "Select a settlement to see its entries." }
            }
        }
    }
}

#[component]
fn SettlementDetailPane(
    id: String,
    categories: Vec<FinanceCategoryResponse>,
    refresh: Signal<u32>,
) -> Element {
    let mut refresh = refresh;
    let mut detail: Signal<Option<FinanceSettlementDetailResponse>> = use_signal(|| None);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut loading = use_signal(|| true);
    let mut show_edit = use_signal(|| false);
    let mut entry_kind: Signal<Option<String>> = use_signal(|| None);
    let mut confirm_delete = use_signal(|| false);
    let mut entry_to_delete: Signal<Option<SettlementEntryResponse>> = use_signal(|| None);
    let nav = use_navigator();

    let load_id = id.clone();
    use_effect(move || {
        let _ = refresh();
        let id = load_id.clone();
        spawn(async move {
            loading.set(true);
            match use_finance::get_settlement(&id).await {
                Ok(d) => {
                    detail.set(Some(d));
                    error.set(None);
                }
                Err(e) => error.set(Some(e)),
            }
            loading.set(false);
        });
    });

    let delete_id = id.clone();
    let entries_settlement_id = id.clone();

    rsx! {
        div { class: "space-y-3",
            Link {
                to: Route::FinanceSettlements {},
                class: "btn btn-ghost btn-sm -ml-2 lg:hidden",
                IconChevronLeft {}
                span { "All settlements" }
            }

            if let Some(e) = error() {
                div { class: "alert alert-error text-sm", "{e}" }
            }

            if let Some(d) = detail() {
                {
                    let s = d.settlement.clone();
                    let status_class = settlement_status_class(&s.status);
                    let category_name = s
                        .category_id
                        .as_deref()
                        .and_then(|cid| category_label(&categories, cid));
                    let total_minor = s.amount_minor + s.charged_minor;
                    let progress = if total_minor > 0 {
                        ((s.paid_minor + s.forgiven_minor) * 100 / total_minor).clamp(0, 100)
                    } else {
                        0
                    };
                    let next_payment = s
                        .next_payment_at
                        .as_ref()
                        .filter(|_| s.status == "open")
                        .map(|due| (short_date(due), is_overdue(due)));
                    let currency = s.currency.clone();
                    let delete_id_btn = delete_id.clone();
                    rsx! {
                        div { class: "rounded-lg border border-base-300 bg-base-100 p-4 shadow-sm",
                            div { class: "flex flex-wrap items-start justify-between gap-3",
                                div { class: "min-w-0",
                                    div { class: "flex flex-wrap items-center gap-2",
                                        h2 { class: "break-words text-lg font-semibold", "{s.description}" }
                                        span { class: "{status_class}", "{s.status}" }
                                    }
                                    div { class: "mt-1 flex flex-wrap items-center gap-x-3 gap-y-1 text-sm opacity-70",
                                        span { "{settlement_direction_phrase(&s.direction, &s.counterparty)}" }
                                        span { "Opened {short_date(&s.opened_at)}" }
                                        if let Some(name) = category_name {
                                            span { class: "badge badge-outline badge-sm", "{name}" }
                                        }
                                    }
                                }
                                div { class: "flex shrink-0 gap-1",
                                    button {
                                        class: "btn btn-ghost btn-sm",
                                        onclick: move |_| show_edit.set(true),
                                        "Edit"
                                    }
                                    if confirm_delete() {
                                        button {
                                            class: "btn btn-error btn-sm",
                                            onclick: move |_| {
                                                let did = delete_id_btn.clone();
                                                spawn(async move {
                                                    match use_finance::delete_settlement(&did).await {
                                                        Ok(_) => {
                                                            refresh += 1;
                                                            nav.push(Route::FinanceSettlements {});
                                                        }
                                                        Err(e) => error.set(Some(e)),
                                                    }
                                                });
                                            },
                                            "Confirm delete"
                                        }
                                    } else {
                                        button {
                                            class: "btn btn-ghost btn-sm text-error",
                                            onclick: move |_| confirm_delete.set(true),
                                            "Delete"
                                        }
                                    }
                                }
                            }

                            if let Some((due, overdue)) = next_payment {
                                div {
                                    class: if overdue { "alert alert-warning mt-3 py-2 text-sm" } else { "alert mt-3 py-2 text-sm" },
                                    if overdue {
                                        span { "Next payment was due {due}" }
                                    } else {
                                        span { "Next payment expected {due}" }
                                    }
                                }
                            }

                            if let Some(note) = s.notes.as_ref() {
                                div { class: "mt-3 whitespace-pre-wrap rounded-lg bg-base-200 p-3 text-sm", "{note}" }
                            }

                            progress {
                                class: "progress progress-primary mt-4 w-full",
                                value: "{progress}",
                                max: "100",
                            }
                            div { class: "mt-3 grid grid-cols-2 gap-2 sm:grid-cols-5",
                                div {
                                    div { class: "text-xs opacity-60", "Original" }
                                    div { class: "font-mono", "{format_money(s.amount_minor, &currency)}" }
                                }
                                div {
                                    div { class: "text-xs opacity-60", "Charges" }
                                    div { class: "font-mono text-info", "{format_money(s.charged_minor, &currency)}" }
                                }
                                div {
                                    div { class: "text-xs opacity-60", "Paid" }
                                    div { class: "font-mono text-success", "{format_money(s.paid_minor, &currency)}" }
                                }
                                div {
                                    div { class: "text-xs opacity-60", "Forgiven" }
                                    div { class: "font-mono text-warning", "{format_money(s.forgiven_minor, &currency)}" }
                                }
                                div {
                                    div { class: "text-xs opacity-60", "Outstanding" }
                                    div { class: "font-mono font-semibold", "{format_money(s.outstanding_minor, &currency)}" }
                                }
                            }
                        }

                        div { class: "rounded-lg border border-base-300 bg-base-100 p-4 shadow-sm",
                            div { class: "flex flex-wrap items-center justify-between gap-2",
                                h3 { class: "font-semibold", "Entries" }
                                div { class: "flex flex-wrap gap-2",
                                    if s.status == "open" {
                                        button {
                                            class: "btn btn-outline btn-sm",
                                            onclick: move |_| entry_kind.set(Some("payment".into())),
                                            "Add payment"
                                        }
                                        button {
                                            class: "btn btn-outline btn-sm",
                                            onclick: move |_| entry_kind.set(Some("forgiveness".into())),
                                            "Forgive"
                                        }
                                    }
                                    button {
                                        class: "btn btn-outline btn-sm",
                                        onclick: move |_| entry_kind.set(Some("charge".into())),
                                        "Add charge"
                                    }
                                }
                            }
                            if d.entries.is_empty() {
                                p { class: "mt-3 text-sm opacity-60", "No entries yet. Payments, forgiveness, and charges appear here." }
                            } else {
                                div { class: "mt-3 divide-y divide-base-300 rounded-lg border border-base-300",
                                    {d.entries.iter().map(|entry| {
                                        let to_delete = entry.clone();
                                        rsx! {
                                            SettlementEntryRow {
                                                key: "{entry.id}",
                                                entry: entry.clone(),
                                                currency: currency.clone(),
                                                on_delete: move |_| entry_to_delete.set(Some(to_delete.clone())),
                                            }
                                        }
                                    })}
                                }
                            }
                        }

                        if let Some(entry) = entry_to_delete() {
                            ConfirmDialog {
                                title: "Delete entry?",
                                text: format!(
                                    "The entry \"{}\" of {} from {} will be deleted.",
                                    entry_kind_label(&entry.kind),
                                    format_money(entry.amount_minor, &s.currency),
                                    short_date(&entry.date),
                                ),
                                confirm: "Delete",
                                on_confirm: move |_| {
                                    let sid = entries_settlement_id.clone();
                                    let eid = entry.id.clone();
                                    spawn(async move {
                                        match use_finance::delete_settlement_entry(&sid, &eid).await {
                                            Ok(_) => refresh += 1,
                                            Err(e) => error.set(Some(e)),
                                        }
                                    });
                                },
                                on_close: move |_| entry_to_delete.set(None),
                            }
                        }
                        if show_edit() {
                            SettlementFormModal {
                                key: "{s.id}-edit",
                                initial: Some(s.clone()),
                                categories: categories.clone(),
                                on_close: move |_| show_edit.set(false),
                                on_saved: move |_| { show_edit.set(false); refresh += 1; },
                            }
                        }
                        if let Some(kind) = entry_kind() {
                            SettlementEntryModal {
                                key: "{s.id}-{kind}",
                                settlement: s.clone(),
                                default_kind: kind.clone(),
                                on_close: move |_| entry_kind.set(None),
                                on_saved: move |_| { entry_kind.set(None); refresh += 1; },
                            }
                        }
                    }
                }
            } else if loading() {
                div { class: "py-12 text-center opacity-60", "Loading settlement…" }
            }
        }
    }
}

#[component]
fn SettlementEntryRow(
    entry: SettlementEntryResponse,
    currency: String,
    on_delete: EventHandler<()>,
) -> Element {
    let label = entry_kind_label(&entry.kind);
    let amount_class = entry_amount_class(&entry.kind);
    let sign = if entry.kind == "charge" { "+" } else { "-" };
    rsx! {
        div { class: "flex flex-wrap items-center justify-between gap-2 px-3 py-2 text-sm",
            div { class: "min-w-0",
                div { class: "flex flex-wrap items-center gap-2",
                    span { class: "font-medium", "{label}" }
                    span { class: "opacity-60", "{short_date(&entry.date)}" }
                    if let Some(cp) = entry.counterparty.as_ref() {
                        span { class: "opacity-80", "{cp}" }
                    }
                }
                if let Some(note) = entry.note.as_ref() {
                    div { class: "mt-0.5 break-words opacity-70", "{note}" }
                }
                if entry.linked_transaction_id.is_some() {
                    div { class: "mt-0.5 text-xs opacity-60", "Linked transaction" }
                }
            }
            div { class: "flex items-center gap-2",
                span { class: "{amount_class}", "{sign}{format_money(entry.amount_minor, &currency)}" }
                button {
                    class: "btn btn-ghost btn-xs text-error",
                    onclick: move |_| on_delete.call(()),
                    "Delete"
                }
            }
        }
    }
}

#[component]
fn SettlementFormModal(
    initial: Option<FinanceSettlementResponse>,
    categories: Vec<FinanceCategoryResponse>,
    on_close: EventHandler<()>,
    on_saved: EventHandler<()>,
) -> Element {
    let editing = initial.is_some();
    let initial_id = initial.as_ref().map(|s| s.id.clone());
    let mut counterparty = use_signal(|| {
        initial
            .as_ref()
            .map(|s| s.counterparty.clone())
            .unwrap_or_default()
    });
    let mut direction = use_signal(|| {
        initial
            .as_ref()
            .map(|s| s.direction.clone())
            .unwrap_or_else(|| "owed_to_me".to_string())
    });
    let mut amount = use_signal(|| {
        initial
            .as_ref()
            .map(|s| format_money_input(s.amount_minor))
            .unwrap_or_default()
    });
    let mut currency = use_signal(|| {
        initial
            .as_ref()
            .map(|s| s.currency.clone())
            .unwrap_or_else(|| "EUR".to_string())
    });
    let mut category_id = use_signal(|| {
        initial
            .as_ref()
            .and_then(|s| s.category_id.clone())
            .unwrap_or_default()
    });
    let mut description = use_signal(|| {
        initial
            .as_ref()
            .map(|s| s.description.clone())
            .unwrap_or_default()
    });
    let mut notes = use_signal(|| {
        initial
            .as_ref()
            .and_then(|s| s.notes.clone())
            .unwrap_or_default()
    });
    let mut opened_at = use_signal(|| {
        initial
            .as_ref()
            .map(|s| short_date(&s.opened_at))
            .unwrap_or_else(local_time::today)
    });
    let mut next_payment_at = use_signal(|| {
        initial
            .as_ref()
            .and_then(|s| s.next_payment_at.as_deref().map(short_date))
            .unwrap_or_default()
    });
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut saving = use_signal(|| false);
    let mut created_categories: Signal<Vec<FinanceCategoryResponse>> = use_signal(Vec::new);
    let mut new_category_open = use_signal(|| false);
    let mut new_category_name = use_signal(String::new);
    let mut creating_category = use_signal(|| false);

    rsx! {
        div { class: "modal modal-open",
            div { class: "modal-box max-w-2xl",
                h3 { class: "font-bold text-lg mb-3",
                    if editing { "Edit settlement" } else { "New settlement" }
                }
                if let Some(e) = error() {
                    div { class: "alert alert-error mb-3 text-sm", "{e}" }
                }
                div { class: "grid gap-3 sm:grid-cols-2",
                    label { class: "form-control sm:col-span-2",
                        span { class: "label-text pb-1", "Description" }
                        input {
                            class: "input input-bordered",
                            value: "{description}",
                            oninput: move |e| description.set(e.value()),
                        }
                    }
                    label { class: "form-control",
                        span { class: "label-text pb-1", "Counterparty" }
                        input {
                            class: "input input-bordered",
                            value: "{counterparty}",
                            oninput: move |e| counterparty.set(e.value()),
                        }
                    }
                    label { class: "form-control",
                        span { class: "label-text pb-1", "Direction" }
                        select {
                            class: "select select-bordered",
                            onchange: move |e| direction.set(e.value()),
                            option { value: "owed_to_me", selected: direction() == "owed_to_me", "Owed to me" }
                            option { value: "owed_by_me", selected: direction() == "owed_by_me", "Owed by me" }
                        }
                    }
                    label { class: "form-control",
                        span { class: "label-text pb-1", "Amount" }
                        input {
                            class: "input input-bordered",
                            inputmode: "decimal",
                            value: "{amount}",
                            oninput: move |e| amount.set(e.value()),
                        }
                    }
                    label { class: "form-control",
                        span { class: "label-text pb-1", "Currency" }
                        input {
                            class: "input input-bordered uppercase",
                            maxlength: "3",
                            value: "{currency}",
                            oninput: move |e| currency.set(e.value()),
                        }
                    }
                    label { class: "form-control",
                        span { class: "label-text pb-1", "Opened" }
                        input {
                            r#type: "date",
                            class: "input input-bordered",
                            value: "{opened_at}",
                            oninput: move |e| opened_at.set(e.value()),
                        }
                    }
                    div { class: "form-control",
                        span { class: "label-text pb-1", "Next payment (optional)" }
                        div { class: "flex items-center gap-2",
                            input {
                                r#type: "date",
                                class: "input input-bordered min-w-0 flex-1",
                                value: "{next_payment_at}",
                                oninput: move |e| next_payment_at.set(e.value()),
                            }
                            if !next_payment_at().is_empty() {
                                button {
                                    r#type: "button",
                                    class: "btn btn-ghost btn-sm",
                                    onclick: move |_| next_payment_at.set(String::new()),
                                    "Clear"
                                }
                            }
                        }
                    }
                    label { class: "form-control",
                        span { class: "label-text pb-1", "Category" }
                        select {

                            class: "select select-bordered",

                            onchange: move |e| category_id.set(e.value()),
                            option { value: "", selected: category_id().is_empty(), "Uncategorized" }
                            {
                                let opts = with_created(&categories, &created_categories());
                                let selected_id = category_id();
                                category_options(&opts).into_iter().map(move |(id, label)| rsx! {
                                    option { key: "{id}", value: "{id}", selected: id == selected_id, "{label}" }
                                })
                            }
                        }
                    }
                    div { class: "sm:col-span-2",
                        if new_category_open() {
                            div { class: "flex items-center gap-2",
                                input {
                                    class: "input input-bordered input-sm min-w-0 flex-1",
                                    placeholder: "New category name",
                                    value: "{new_category_name}",
                                    oninput: move |e| new_category_name.set(e.value()),
                                }
                                button {
                                    r#type: "button",
                                    class: "btn btn-primary btn-sm",
                                    disabled: creating_category() || new_category_name().trim().is_empty(),
                                    onclick: move |_| {
                                        spawn(async move {
                                            creating_category.set(true);
                                            let req = CreateFinanceCategoryRequest {
                                                name: new_category_name().trim().to_string(),
                                                parent_id: None,
                                                colour: None,
                                            };
                                            match use_finance::create_category(&req).await {
                                                Ok(c) => {
                                                    category_id.set(c.id.clone());
                                                    created_categories.with_mut(|list| list.push(c));
                                                    new_category_name.set(String::new());
                                                    new_category_open.set(false);
                                                    error.set(None);
                                                }
                                                Err(e) => error.set(Some(e)),
                                            }
                                            creating_category.set(false);
                                        });
                                    },
                                    if creating_category() { "Adding…" } else { "Add" }
                                }
                                button {
                                    r#type: "button",
                                    class: "btn btn-ghost btn-sm",
                                    onclick: move |_| {
                                        new_category_open.set(false);
                                        new_category_name.set(String::new());
                                    },
                                    "Cancel"
                                }
                            }
                        } else {
                            button {
                                r#type: "button",
                                class: "btn btn-ghost btn-sm",
                                onclick: move |_| new_category_open.set(true),
                                IconPlus {}
                                span { "New category" }
                            }
                        }
                    }
                    label { class: "form-control sm:col-span-2",
                        span { class: "label-text pb-1", "Notes" }
                        textarea {
                            class: "textarea textarea-bordered min-h-20",
                            value: "{notes}",
                            oninput: move |e| notes.set(e.value()),
                        }
                    }
                }
                div { class: "modal-action",
                    button { class: "btn btn-ghost", onclick: move |_| on_close.call(()), "Cancel" }
                    button {
                        class: "btn btn-primary",
                        disabled: saving(),
                        onclick: move |_| {
                            let id_opt = initial_id.clone();
                            spawn(async move {
                                error.set(None);
                                saving.set(true);
                                let amount_minor = match parse_money(&amount()) {
                                    Ok(v) => v,
                                    Err(e) => {
                                        error.set(Some(e));
                                        saving.set(false);
                                        return;
                                    }
                                };
                                let result = if let Some(id) = id_opt {
                                    // Empty strings clear optional fields — JSON null
                                    // collapses to "leave alone" through the two-level
                                    // Option, so it cannot express "clear".
                                    let req = UpdateFinanceSettlementRequest {
                                        counterparty: Some(counterparty()),
                                        direction: Some(direction()),
                                        amount_minor: Some(amount_minor),
                                        currency: Some(currency()),
                                        category_id: Some(Some(category_id())),
                                        description: Some(description()),
                                        notes: Some(Some(notes())),
                                        opened_at: Some(opened_at()),
                                        next_payment_at: Some(Some(next_payment_at())),
                                        source_transaction_id: None,
                                    };
                                    use_finance::update_settlement(&id, &req).await
                                } else {
                                    let req = CreateFinanceSettlementRequest {
                                        counterparty: counterparty(),
                                        direction: direction(),
                                        amount_minor,
                                        currency: currency(),
                                        category_id: if category_id().is_empty() { None } else { Some(category_id()) },
                                        description: description(),
                                        notes: if notes().trim().is_empty() { None } else { Some(notes()) },
                                        opened_at: opened_at(),
                                        next_payment_at: if next_payment_at().is_empty() { None } else { Some(next_payment_at()) },
                                        source_transaction_id: None,
                                    };
                                    use_finance::create_settlement(&req).await
                                };
                                match result {
                                    Ok(_) => on_saved.call(()),
                                    Err(e) => {
                                        error.set(Some(e));
                                        saving.set(false);
                                    }
                                }
                            });
                        },
                        if saving() { "Saving…" } else { "Save" }
                    }
                }
            }
        }
    }
}

#[component]
fn SettlementEntryModal(
    settlement: FinanceSettlementResponse,
    default_kind: String,
    on_close: EventHandler<()>,
    on_saved: EventHandler<()>,
) -> Element {
    let closed = settlement.status != "open";
    let mut kind = use_signal(|| default_kind.clone());
    let mut amount = use_signal(|| {
        if default_kind == "charge" {
            String::new()
        } else {
            format_money_input(settlement.outstanding_minor)
        }
    });
    let mut counterparty = use_signal(String::new);
    let mut date = use_signal(local_time::today);
    let mut note = use_signal(String::new);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut saving = use_signal(|| false);
    let settlement_id = settlement.id.clone();

    rsx! {
        div { class: "modal modal-open",
            div { class: "modal-box max-w-md",
                h3 { class: "font-bold text-lg mb-3", "Add settlement entry" }
                p { class: "mb-3 text-sm opacity-70",
                    "Remaining: {format_money(settlement.outstanding_minor, &settlement.currency)}"
                }
                if let Some(e) = error() {
                    div { class: "alert alert-error mb-3 text-sm", "{e}" }
                }
                div { class: "space-y-3",
                    label { class: "form-control",
                        span { class: "label-text pb-1", "Type" }
                        select {
                            class: "select select-bordered",
                            onchange: move |e| kind.set(e.value()),
                            if !closed {
                                option { value: "payment", selected: kind() == "payment", "Payment" }
                                option { value: "forgiveness", selected: kind() == "forgiveness", "Forgiveness" }
                            }
                            option { value: "charge", selected: kind() == "charge", "Charge" }
                        }
                    }
                    if kind() == "charge" {
                        p { class: "text-xs opacity-70",
                            "A charge adds to the amount owed — use it for a new obligation under the same settlement."
                        }
                    }
                    label { class: "form-control",
                        span { class: "label-text pb-1", "Amount" }
                        input {
                            class: "input input-bordered",
                            inputmode: "decimal",
                            value: "{amount}",
                            oninput: move |e| amount.set(e.value()),
                        }
                    }
                    label { class: "form-control",
                        span { class: "label-text pb-1", "Counterparty override" }
                        input {
                            class: "input input-bordered",
                            placeholder: "{settlement.counterparty}",
                            value: "{counterparty}",
                            oninput: move |e| counterparty.set(e.value()),
                        }
                    }
                    label { class: "form-control",
                        span { class: "label-text pb-1", "Date" }
                        input {
                            r#type: "date",
                            class: "input input-bordered",
                            value: "{date}",
                            oninput: move |e| date.set(e.value()),
                        }
                    }
                    label { class: "form-control",
                        span { class: "label-text pb-1", "Note" }
                        textarea {
                            class: "textarea textarea-bordered min-h-20",
                            value: "{note}",
                            oninput: move |e| note.set(e.value()),
                        }
                    }
                }
                div { class: "modal-action",
                    button { class: "btn btn-ghost", onclick: move |_| on_close.call(()), "Cancel" }
                    button {
                        class: "btn btn-primary",
                        disabled: saving(),
                        onclick: move |_| {
                            let sid = settlement_id.clone();
                            spawn(async move {
                                error.set(None);
                                saving.set(true);
                                let amount_minor = match parse_money(&amount()) {
                                    Ok(v) => v,
                                    Err(e) => {
                                        error.set(Some(e));
                                        saving.set(false);
                                        return;
                                    }
                                };
                                let req = CreateSettlementEntryRequest {
                                    kind: kind(),
                                    counterparty: if counterparty().trim().is_empty() { None } else { Some(counterparty()) },
                                    amount_minor,
                                    date: date(),
                                    linked_transaction_id: None,
                                    note: if note().trim().is_empty() { None } else { Some(note()) },
                                };
                                match use_finance::create_settlement_entry(&sid, &req).await {
                                    Ok(_) => on_saved.call(()),
                                    Err(e) => {
                                        error.set(Some(e));
                                        saving.set(false);
                                    }
                                }
                            });
                        },
                        if saving() { "Saving…" } else { "Save" }
                    }
                }
            }
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Transactions tab
// ─────────────────────────────────────────────────────────────────────────

const UNCATEGORIZED_FILTER: &str = "__uncategorized__";

#[component]
fn TransactionActions(
    transaction: TransactionResponse,
    edit_target: Signal<Option<TransactionResponse>>,
    rule_from_tx: Signal<Option<TransactionResponse>>,
    delete_target: Signal<Option<TransactionResponse>>,
) -> Element {
    let mut edit_target = edit_target;
    let mut rule_from_tx = rule_from_tx;
    let mut delete_target = delete_target;
    let t_edit = transaction.clone();
    let t_rule = transaction.clone();
    let t_delete = transaction.clone();

    rsx! {
        div { class: "dropdown dropdown-end",
            div {
                tabindex: "0",
                role: "button",
                "aria-label": "Transaction menu",
                class: "btn btn-ghost btn-xs btn-circle",
                IconMoreVertical {}
            }
            ul {
                tabindex: "0",
                class: "menu dropdown-content bg-base-100 rounded-box shadow z-10 w-36 p-1",
                if !transaction.is_split {
                    li {
                        a {
                            onclick: move |_| {
                                close_menu();
                                edit_target.set(Some(t_edit.clone()));
                            },
                            "Edit"
                        }
                    }
                }
                li {
                    a {
                        onclick: move |_| {
                            close_menu();
                            rule_from_tx.set(Some(t_rule.clone()));
                        },
                        "Create rule..."
                    }
                }
                li {
                    a {
                        class: "text-error",
                        onclick: move |_| {
                            close_menu();
                            delete_target.set(Some(t_delete.clone()));
                        },
                        "Delete"
                    }
                }
            }
        }
    }
}

const TRANSACTIONS_PAGE: u32 = 50;
/// The server answers at most this many transactions at once.
const TRANSACTIONS_MAX: u32 = 500;

fn non_empty(value: &str) -> Option<&str> {
    Some(value).filter(|v| !v.is_empty())
}

#[derive(Clone, Default, PartialEq)]
struct TransactionFilter {
    account: String,
    /// A category id or `UNCATEGORIZED_FILTER`.
    category: Option<String>,
    uncategorized: bool,
    from: String,
    to: String,
    reconciliations: bool,
}

impl TransactionFilter {
    fn has_dates(&self) -> bool {
        !self.from.is_empty() || !self.to.is_empty()
    }

    async fn load(&self, limit: u32, skip: u32) -> Result<TransactionListResponse, String> {
        let category = self.category.as_deref();
        use_finance::list_transactions(
            non_empty(&self.account),
            category.filter(|c| *c != UNCATEGORIZED_FILTER),
            self.uncategorized || category == Some(UNCATEGORIZED_FILTER),
            non_empty(&self.from),
            non_empty(&self.to),
            self.reconciliations,
            limit,
            skip,
        )
        .await
    }

    async fn load_summary(&self) -> Result<CategorySummaryResponse, String> {
        use_finance::transaction_category_summary(
            non_empty(&self.account),
            self.uncategorized,
            non_empty(&self.from),
            non_empty(&self.to),
            self.reconciliations,
        )
        .await
    }
}

#[component]
fn TransactionsTab() -> Element {
    let mut transactions: Signal<Vec<TransactionResponse>> = use_signal(Vec::new);
    let mut total: Signal<u64> = use_signal(|| 0);
    let mut accounts: Signal<Vec<AccountResponse>> = use_signal(Vec::new);
    let mut categories: Signal<Vec<FinanceCategoryResponse>> = use_signal(Vec::new);
    let mut accounts_loaded = use_signal(|| false);
    let mut loading = use_signal(|| true);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut refresh = use_signal(|| 0u32);
    let mut show_create = use_signal(|| false);
    let mut show_duplicates = use_signal(|| false);
    let mut edit_target: Signal<Option<TransactionResponse>> = use_signal(|| None);
    let mut rule_from_tx: Signal<Option<TransactionResponse>> = use_signal(|| None);
    let mut delete_target: Signal<Option<TransactionResponse>> = use_signal(|| None);
    let mut filter = use_signal(TransactionFilter::default);
    let mut split_view = use_signal(|| false);
    let breakdown_expanded = use_signal(|| false);
    let mut balances: Signal<HashMap<String, i64>> = use_signal(HashMap::new);
    let mut summary: Signal<Option<CategorySummaryResponse>> = use_signal(|| None);
    let mut loading_more = use_signal(|| false);
    let mut shown_filter: Signal<Option<TransactionFilter>> = use_signal(|| None);
    let latest_list = use_latest();
    let latest_accounts = use_latest();
    let latest_summary = use_latest();

    // An import can create accounts and a rule form categories, so their names
    // are read again with every refresh.
    use_effect(move || {
        let _ = refresh();
        let ticket = latest_accounts.start();
        spawn(async move {
            if let Ok(list) = use_finance::list_categories().await {
                categories.set(list);
            }
            match use_finance::list_accounts().await {
                Ok(list) => {
                    accounts.set(list.clone());
                    accounts_loaded.set(true);
                    let loaded = load_balances(&list).await;
                    if latest_accounts.is(ticket) {
                        balances.set(loaded);
                    }
                }
                Err(e) => error.set(Some(e)),
            }
        });
    });

    use_effect(move || {
        let _ = refresh();
        let wanted = filter();
        let ticket = latest_list.start();
        let same_filter = shown_filter.peek().as_ref() == Some(&wanted);
        // Someone who edits a row far down the list wants to stay there.
        let limit = if same_filter {
            (transactions.peek().len() as u32).clamp(TRANSACTIONS_PAGE, TRANSACTIONS_MAX)
        } else {
            TRANSACTIONS_PAGE
        };
        spawn(async move {
            loading.set(true);
            loading_more.set(false);
            let result = wanted.load(limit, 0).await;
            if !latest_list.is(ticket) {
                return;
            }
            match result {
                Ok(resp) => {
                    transactions.set(resp.items);
                    total.set(resp.total);
                    shown_filter.set(Some(wanted));
                    error.set(None);
                }
                Err(e) => {
                    if !same_filter {
                        transactions.set(Vec::new());
                        total.set(0);
                        shown_filter.set(None);
                    }
                    error.set(Some(e));
                }
            }
            loading.set(false);
        });
    });

    use_effect(move || {
        let _ = refresh();
        let wanted = filter();
        let ticket = latest_summary.start();
        if !wanted.has_dates() {
            summary.set(None);
            return;
        }
        spawn(async move {
            let result = wanted.load_summary().await;
            if !latest_summary.is(ticket) {
                return;
            }
            match result {
                Ok(loaded) => summary.set(Some(loaded)),
                Err(e) => {
                    summary.set(None);
                    error.set(Some(e));
                }
            }
        });
    });

    // Must stay `Fn`, so signals are only written inside the future.
    let trigger_load_more = move || {
        if *loading_more.peek() || *loading.peek() {
            return;
        }
        let wanted = filter.peek().clone();
        let skip = transactions.peek().len() as u32;
        let ticket = latest_list.start();
        spawn(async move {
            loading_more.set(true);
            let result = wanted.load(TRANSACTIONS_PAGE, skip).await;
            if !latest_list.is(ticket) {
                return;
            }
            match result {
                Ok(resp) => {
                    total.set(resp.total);
                    // Rows move when something is added elsewhere meanwhile.
                    let mut list = transactions.write();
                    for item in resp.items {
                        if !list.iter().any(|t| t.id == item.id) {
                            list.push(item);
                        }
                    }
                }
                Err(e) => error.set(Some(e)),
            }
            loading_more.set(false);
        });
    };

    let accounts_for_select = accounts();
    let no_accounts = accounts_loaded() && accounts_for_select.is_empty();
    let has_active_account = accounts_for_select.iter().any(|a| a.archived_at.is_none());
    let has_dates = filter().has_dates();
    let balance_map = balances();
    let selected_category_label = filter().category.map(|id| {
        if id == UNCATEGORIZED_FILTER {
            "Uncategorized".to_string()
        } else {
            category_label(&categories(), &id).unwrap_or_else(|| "Selected category".into())
        }
    });

    let preset = {
        let filter = filter();
        let range = (filter.from, filter.to);
        DATE_PRESETS
            .iter()
            .map(|(id, _)| *id)
            .find(|id| date_range_for_preset(id) == range)
    };

    let render_row = move |t: &TransactionResponse| -> Element {
        let date_short = t.date.split('T').next().unwrap_or(&t.date).to_string();
        let account = accounts()
            .iter()
            .find(|a| a.id == t.account_id)
            .map(|a| a.name.clone())
            .unwrap_or_else(|| "?".into());
        let cat = t
            .category_id
            .as_deref()
            .map(|id| category_label(&categories(), id).unwrap_or_else(|| "?".into()));
        rsx! {
            tr { key: "{t.id}",
                td { class: "whitespace-nowrap font-mono text-sm", "{date_short}" }
                td { class: "min-w-0", "{account}" }
                td { class: "min-w-0 break-words",
                    "{t.description}"
                    if t.is_split { span { class: "badge badge-ghost ml-2 text-xs", "split" } }
                    if t.source_snapshot_id.is_some() {
                        span { class: "badge badge-warning ml-2 text-xs", "reconciliation" }
                    }
                }
                td { class: "opacity-80 truncate",
                    if let Some(name) = cat { "{name}" } else { span { class: "opacity-50 italic", "—" } }
                }
                td {
                    class: if t.amount_minor < 0 { "text-right font-mono text-error" } else { "text-right font-mono text-success" },
                    "{format_money(t.amount_minor, &t.currency)}"
                }
                td { class: "text-right",
                    TransactionActions {
                        transaction: t.clone(),
                        edit_target,
                        rule_from_tx,
                            delete_target,
                        }
                }
            }
        }
    };

    let render_split_row = move |t: &TransactionResponse| -> Element {
        let date_short = t.date.split('T').next().unwrap_or(&t.date).to_string();
        let cat = t
            .category_id
            .as_deref()
            .map(|id| category_label(&categories(), id).unwrap_or_else(|| "?".into()));
        rsx! {
            tr { key: "{t.id}",
                td { class: "whitespace-nowrap font-mono text-sm", "{date_short}" }
                td { class: "min-w-0 break-words",
                    "{t.description}"
                    if t.is_split { span { class: "badge badge-ghost ml-2 text-xs", "split" } }
                    if t.source_snapshot_id.is_some() {
                        span { class: "badge badge-warning ml-2 text-xs", "reconciliation" }
                    }
                }
                td { class: "opacity-80 truncate",
                    if let Some(name) = cat { "{name}" } else { span { class: "opacity-50 italic", "—" } }
                }
                td {
                    class: if t.amount_minor < 0 { "text-right font-mono text-error" } else { "text-right font-mono text-success" },
                    "{format_money(t.amount_minor, &t.currency)}"
                }
                td { class: "text-right",
                    TransactionActions {
                        transaction: t.clone(),
                        edit_target,
                        rule_from_tx,
                            delete_target,
                        }
                }
            }
        }
    };

    let render_mobile_item = move |t: &TransactionResponse| -> Element {
        let date_short = t.date.split('T').next().unwrap_or(&t.date).to_string();
        let account = accounts()
            .iter()
            .find(|a| a.id == t.account_id)
            .map(|a| a.name.clone())
            .unwrap_or_else(|| "?".into());
        let cat = t
            .category_id
            .as_deref()
            .map(|id| category_label(&categories(), id).unwrap_or_else(|| "?".into()));
        let amount_class = if t.amount_minor < 0 {
            "font-mono text-sm font-semibold text-error text-right break-words"
        } else {
            "font-mono text-sm font-semibold text-success text-right break-words"
        };
        rsx! {
            div {
                key: "{t.id}",
                class: "rounded-lg border border-base-300 bg-base-100 px-3 py-3 shadow-sm min-w-0",
                div { class: "grid grid-cols-[minmax(0,1fr)_auto] gap-2 items-start",
                    div { class: "min-w-0",
                        div { class: "flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-base-content/60",
                            span { class: "font-mono", "{date_short}" }
                            span { class: "truncate max-w-full", "{account}" }
                        }
                        div { class: "mt-1 font-medium leading-snug break-words",
                            "{t.description}"
                        }
                    }
                    div { class: "flex items-start justify-end gap-1 min-w-0 max-w-[10rem]",
                        div { class: "{amount_class}", "{format_money(t.amount_minor, &t.currency)}" }
                        TransactionActions {
                            transaction: t.clone(),
                            edit_target,
                            rule_from_tx,
                                delete_target,
                            }
                    }
                }
                div { class: "mt-2 flex flex-wrap items-center gap-1 text-xs",
                    if let Some(name) = cat {
                        span { class: "badge badge-outline badge-sm max-w-full truncate", "{name}" }
                    } else {
                        span { class: "badge badge-ghost badge-sm opacity-70", "Uncategorized" }
                    }
                    if t.is_split { span { class: "badge badge-ghost badge-sm", "split" } }
                    if t.source_snapshot_id.is_some() {
                        span { class: "badge badge-warning badge-sm", "reconciliation" }
                    }
                }
            }
        }
    };

    rsx! {
        div { class: "mb-4 space-y-3",
            div { class: "flex items-center justify-between gap-3",
                h2 { class: "text-xl font-semibold", "Transactions" }
                div { class: "flex flex-wrap justify-end gap-2",
                    button {
                        class: "btn btn-ghost btn-sm",
                        disabled: !accounts_loaded() || no_accounts,
                        onclick: move |_| show_duplicates.set(true),
                        "Find duplicates"
                    }
                    button {
                        class: "btn btn-primary btn-sm",
                        disabled: !has_active_account,
                        onclick: move |_| show_create.set(true),
                        IconPlus {}
                        span { "Add transaction" }
                    }
                }
            }
            div { class: "rounded-lg border border-base-300 bg-base-100 p-3 shadow-sm",
                div { class: "grid grid-cols-2 gap-2 md:grid-cols-4 xl:grid-cols-5",
                    label { class: "form-control col-span-2 xl:col-span-2 min-w-0",
                        span { class: "block text-xs opacity-70 pb-1", "Account" }
                        select {
                            class: "select select-bordered select-sm w-full min-w-0",
                            onchange: move |e| filter.write().account = e.value(),
                            option { value: "", selected: filter().account.is_empty(), "All accounts" }
                            {accounts().iter().map(|a| rsx! {
                                option {
                                    key: "{a.id}",
                                    value: "{a.id}",
                                    selected: filter().account == a.id,
                                    "{a.name}"
                                }
                            })}
                        }
                    }
                    label { class: "form-control col-span-2 md:col-span-1 xl:col-span-1 min-w-0",
                        span { class: "block text-xs opacity-70 pb-1", "Range" }
                        select {
                            class: "select select-bordered select-sm w-full min-w-0",
                            onchange: move |e| {
                                let (from, to) = date_range_for_preset(&e.value());
                                let mut filter = filter.write();
                                filter.from = from;
                                filter.to = to;
                            },
                            option { value: "", selected: preset.is_none(), disabled: true, "Own range" }
                            for (id, label) in DATE_PRESETS {
                                option { key: "{id}", value: id, selected: preset == Some(id), {label} }
                            }
                        }
                    }
                    label { class: "form-control min-w-0",
                        span { class: "block text-xs opacity-70 pb-1", "From" }
                        input {
                            r#type: "date",
                            class: "input input-bordered input-sm w-full min-w-0",
                            value: "{filter().from}",
                            oninput: move |e| filter.write().from = e.value(),
                        }
                    }
                    label { class: "form-control min-w-0",
                        span { class: "block text-xs opacity-70 pb-1", "To" }
                        input {
                            r#type: "date",
                            class: "input input-bordered input-sm w-full min-w-0",
                            value: "{filter().to}",
                            oninput: move |e| filter.write().to = e.value(),
                        }
                    }
                    div { class: "col-span-full grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-2",
                        label { class: "flex h-8 items-center gap-2 rounded border border-base-300 bg-base-200/40 px-3 text-sm cursor-pointer min-w-0",
                            input {
                                r#type: "checkbox",
                                class: "checkbox checkbox-sm",
                                checked: filter().uncategorized,
                                onchange: move |e| {
                                    let mut filter = filter.write();
                                    filter.uncategorized = e.checked();
                                    if filter.uncategorized {
                                        filter.category = None;
                                    }
                                },
                            }
                            span { class: "truncate", "Uncategorized only" }
                        }
                        label { class: "flex h-8 items-center gap-2 rounded border border-base-300 bg-base-200/40 px-3 text-sm cursor-pointer min-w-0",
                            input {
                                r#type: "checkbox",
                                class: "checkbox checkbox-sm",
                                checked: filter().reconciliations,
                                onchange: move |e| filter.write().reconciliations = e.checked(),
                            }
                            span { class: "truncate", "Show reconciliations" }
                        }
                        {
                            let date_set = has_dates;
                            rsx! {
                                label { class: "hidden lg:flex h-8 items-center gap-2 rounded border border-base-300 bg-base-200/40 px-3 text-sm cursor-pointer min-w-0",
                                    input {
                                        r#type: "checkbox",
                                        class: "checkbox checkbox-sm",
                                        checked: split_view() && date_set,
                                        disabled: !date_set,
                                        onchange: move |e| split_view.set(e.checked()),
                                    }
                                    span {
                                        class: if date_set { "truncate" } else { "truncate opacity-50" },
                                        "Income / Expenses"
                                    }
                                }
                            }
                        }
                    }
                    if let Some(label) = selected_category_label.clone() {
                        div { class: "col-span-full flex flex-wrap items-center gap-2 rounded bg-primary/10 px-3 py-2 text-sm",
                            span { class: "text-base-content/70", "Category" }
                            span { class: "font-medium", "{label}" }
                            button {
                                r#type: "button",
                                class: "btn btn-ghost btn-xs",
                                onclick: move |_| filter.write().category = None,
                                "Clear"
                            }
                        }
                    }
                }
            }
        }
        if no_accounts {
            div { class: "alert alert-info mb-3",
                "No accounts yet — add one from the Accounts page, or import a CSV with an IBAN-aware schema to auto-create one."
            }
        }
        if accounts_loaded() && !no_accounts {
            SummaryStrip {
                accounts: accounts_for_select.clone(),
                categories: categories(),
                balances: balance_map,
                summary: summary(),
                account_filter: filter().account,
                expanded: breakdown_expanded,
                selected_category_filter: filter().category,
                on_category_filter: move |selected| {
                    let mut filter = filter.write();
                    filter.category = selected;
                    filter.uncategorized = false;
                },
            }
        }
        if let Some(e) = error() {
            div { class: "alert alert-error mb-3", "{e}" }
        }
        if loading() && transactions().is_empty() {
            div { class: "flex justify-center py-8", span { class: "loading loading-spinner loading-lg" } }
        } else if transactions().is_empty() {
            div { class: "text-center py-10 opacity-60",
                p { "No transactions match the current filters." }
            }
        } else {
            {
                let show_split = split_view() && has_dates;
                let txs = transactions();
                let filter = filter();
                // From the server, because only part of the rows may be loaded.
                let totals = summary().map(|s| {
                    let category = filter
                        .category
                        .as_deref()
                        .map(|c| Some(c).filter(|c| *c != UNCATEGORIZED_FILTER));
                    summarize(&s.items, &categories(), category)
                });
                let total_text = |amount: fn(&CurrencySummary) -> i64| {
                    totals
                        .iter()
                        .flatten()
                        .filter(|t| amount(t) != 0)
                        .map(|t| format_money(amount(t), &t.currency))
                        .collect::<Vec<_>>()
                        .join(" · ")
                };
                let income_total = total_text(|t| t.income);
                let expense_total = total_text(|t| t.expense);
                rsx! {
                    div { class: "lg:hidden space-y-2",
                        {txs.iter().map(|t| {
                            let item = render_mobile_item(t);
                            rsx! { {item} }
                        })}
                    }
                    div { class: "hidden lg:block",
                        if show_split {
                            div { class: "grid grid-cols-2 gap-4",
                                div { class: "min-w-0",
                                    div { class: "flex justify-between items-baseline mb-2 gap-3",
                                        h3 { class: "font-semibold text-success", "Income" }
                                        span { class: "font-mono text-success text-right",
                                            "{income_total}"
                                        }
                                    }
                                    div { class: "rounded-lg border border-base-300",
                                        table { class: "table table-zebra table-sm w-full table-fixed",
                                            thead { tr {
                                                th { class: "w-28", "Date" }
                                                th { "Description" }
                                                th { class: "w-36", "Category" }
                                                th { class: "w-32 text-right", "Amount" }
                                                th { class: "w-12", "" }
                                            } }
                                            tbody {
                                                {txs.iter().filter(|t| t.amount_minor >= 0).map(|t| {
                                                    let row = render_split_row(t);
                                                    rsx! { {row} }
                                                })}
                                            }
                                        }
                                    }
                                }
                                div { class: "min-w-0",
                                    div { class: "flex justify-between items-baseline mb-2 gap-3",
                                        h3 { class: "font-semibold text-error", "Expenses" }
                                        span { class: "font-mono text-error text-right",
                                            "{expense_total}"
                                        }
                                    }
                                    div { class: "rounded-lg border border-base-300",
                                        table { class: "table table-zebra table-sm w-full table-fixed",
                                            thead { tr {
                                                th { class: "w-28", "Date" }
                                                th { "Description" }
                                                th { class: "w-36", "Category" }
                                                th { class: "w-32 text-right", "Amount" }
                                                th { class: "w-12", "" }
                                            } }
                                            tbody {
                                                {txs.iter().filter(|t| t.amount_minor < 0).map(|t| {
                                                    let row = render_split_row(t);
                                                    rsx! { {row} }
                                                })}
                                            }
                                        }
                                    }
                                }
                            }
                        } else {
                            div { class: "rounded-lg border border-base-300",
                                table { class: "table table-zebra table-sm w-full table-fixed",
                                    thead {
                                        tr {
                                            th { class: "w-32", "Date" }
                                            th { class: "w-44", "Account" }
                                            th { "Description" }
                                            th { class: "w-48", "Category" }
                                            th { class: "w-40 text-right", "Amount" }
                                            th { class: "w-12", "" }
                                        }
                                    }
                                    tbody {
                                        {txs.iter().map(|t| {
                                            let row = render_row(t);
                                            rsx! { {row} }
                                        })}
                                    }
                                }
                            }
                        }
                    }
                }
            }
            div { class: "flex justify-center items-center gap-3 mt-3 text-sm opacity-70",
                span { "{transactions().len()} of {total()}" }
            }
            // Auto-load-more sentinel — fires when the bottom of the
            // list (plus a 400 px lead-in) scrolls into view. Manual
            // "Load more" button is kept as a visible affordance and
            // for browsers where IntersectionObserver glitches.
            if (transactions().len() as u64) < total() && !loading() {
                ScrollSentinel { on_visible: move |_| trigger_load_more() }
                div { class: "flex justify-center mt-2",
                    button {
                        class: "btn btn-sm btn-ghost",
                        disabled: loading_more(),
                        onclick: move |_| trigger_load_more(),
                        if loading_more() { "Loading…" } else { "Load more" }
                    }
                }
            }
        }

        if let Some(t) = delete_target() {
            ConfirmDialog {
                title: "Delete transaction?",
                text: if t.source_snapshot_id.is_some() {
                    format!("The balance check of {} is deleted as well.", short_date(&t.date))
                } else {
                    format!(
                        "\"{}\" of {} from {} will be deleted.",
                        t.description,
                        format_money(t.amount_minor, &t.currency),
                        short_date(&t.date),
                    )
                },
                confirm: "Delete",
                on_confirm: move |_| {
                    let id = t.id.clone();
                    spawn(async move {
                        match use_finance::delete_transaction(&id).await {
                            Ok(_) => refresh += 1,
                            Err(e) => error.set(Some(e)),
                        }
                    });
                },
                on_close: move |_| delete_target.set(None),
            }
        }
        if show_duplicates() {
            DuplicatesModal {
                accounts: accounts_for_select.clone(),
                categories: categories(),
                account: filter().account,
                on_close: move |_| show_duplicates.set(false),
                on_removed: move |_| refresh += 1,
            }
        }
        if show_create() {
            TransactionFormModal {
                initial: None,
                accounts: accounts_for_select.clone(),
                preferred_account: filter().account,
                categories: categories(),
                on_close: move |_| show_create.set(false),
                on_saved: move |_| { show_create.set(false); refresh += 1; },
            }
        }
        if let Some(t) = edit_target() {
            TransactionFormModal {
                key: "{t.id}",
                initial: Some(t.clone()),
                accounts: accounts_for_select.clone(),
                categories: categories(),
                on_close: move |_| edit_target.set(None),
                on_saved: move |_| { edit_target.set(None); refresh += 1; },
            }
        }
        if let Some(t) = rule_from_tx() {
            {

                let prefill = RulePrefill {
                    pattern: t.description.clone(),
                    category_id: t.category_id.clone(),
                    name: t.description.clone(),
                };
                rsx! {
                    RuleFormModal {
                        key: "{t.id}",
                        initial: None,
                        prefill: Some(prefill),
                        categories: categories(),
                        on_close: move |_| rule_from_tx.set(None),
                        on_saved: move |_| { rule_from_tx.set(None); refresh += 1; },
                    }
                }
            }
        }
    }
}

/// Account balances, and with a date range the income and expenses in it,
/// optionally by category. The parent loads everything.
#[component]
fn SummaryStrip(
    accounts: Vec<AccountResponse>,
    categories: Vec<FinanceCategoryResponse>,
    balances: HashMap<String, i64>,
    summary: Option<CategorySummaryResponse>,
    account_filter: String,
    expanded: Signal<bool>,
    selected_category_filter: Option<String>,
    on_category_filter: EventHandler<Option<String>>,
) -> Element {
    let mut expanded = expanded;

    let visible_accounts: Vec<&AccountResponse> = accounts
        .iter()
        .filter(|a| {
            if account_filter.is_empty() {
                a.archived_at.is_none()
            } else {
                a.id == account_filter
            }
        })
        .collect();

    let has_summary = summary.is_some();
    let currencies = summary
        .map(|s| summarize(&s.items, &categories, None))
        .unwrap_or_default();
    let several = currencies.len() > 1;

    rsx! {
        div { class: "mb-4 space-y-2",
            if !visible_accounts.is_empty() {
                div { class: "flex flex-wrap gap-2 items-stretch",
                    {visible_accounts.iter().map(|a| {
                        let balance = balance_text(&balances, a);
                        rsx! {
                            div { key: "{a.id}",
                                class: "bg-base-200 rounded-lg px-3 py-2 min-w-0 w-full sm:w-auto sm:min-w-[10rem]",
                                div { class: "text-xs opacity-70 truncate", "{a.name}" }
                                div { class: "font-mono font-semibold", "{balance}" }
                            }
                        }
                    })}
                }
            }

            if has_summary && currencies.is_empty() {
                p { class: "py-2 text-center text-sm opacity-60",
                    "No transactions in the selected range."
                }
            }
            for c in currencies.iter() {
                div {
                    key: "{c.currency}",
                    class: "grid grid-cols-3 gap-2 rounded-lg border border-base-300 bg-base-100 p-3 shadow-sm",
                    SummaryAmount { label: "Income", amount: c.income, currency: c.currency.clone(), positive: true }
                    SummaryAmount { label: "Expenses", amount: c.expense, currency: c.currency.clone(), positive: false }
                    SummaryAmount {
                        label: "Net",
                        amount: c.income + c.expense,
                        currency: c.currency.clone(),
                        positive: c.income + c.expense >= 0,
                    }
                }
            }
            if !currencies.is_empty() {
                button {
                    class: "btn btn-ghost btn-sm",
                    onclick: move |_| expanded.toggle(),
                    if expanded() { "Hide breakdown" } else { "Show breakdown" }
                }
                if expanded() {
                    for c in currencies {
                        div {
                            key: "{c.currency}",
                            class: "bg-base-100 rounded-lg border border-base-300 p-3",
                            if several {
                                h3 { class: "mb-2 text-sm font-semibold", "{c.currency}" }
                            }
                            CategoryBreakdown {
                                rows: c.rows,
                                currency: c.currency,
                                selected: selected_category_filter.clone(),
                                on_select: on_category_filter,
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn SummaryAmount(label: String, amount: i64, currency: String, positive: bool) -> Element {
    let colour = if positive {
        "text-success"
    } else {
        "text-error"
    };
    rsx! {
        div { class: "rounded bg-base-200/60 px-2 sm:px-3 py-2 min-w-0",
            div { class: "text-xs opacity-60", "{label}" }
            div { class: "text-sm sm:text-lg font-semibold font-mono break-words {colour}",
                "{format_money(amount, &currency)}"
            }
        }
    }
}

/// Parents show the total of their group, so a click can filter by the group
/// or by one subcategory.
#[component]
fn CategoryBreakdown(
    rows: Vec<BreakdownRow>,
    currency: String,
    selected: Option<String>,
    on_select: EventHandler<Option<String>>,
) -> Element {
    let largest = rows
        .iter()
        .flat_map(|row| {
            std::iter::once(row.total.abs()).chain(row.children.iter().map(|c| c.total.abs()))
        })
        .max()
        .unwrap_or(1)
        .max(1);
    let bar = move |id: String, name: String, total: i64, nested: bool| {
        let is_selected = selected.as_deref() == Some(id.as_str());
        let width = total.abs() as f64 / largest as f64 * 100.0;
        let (bar, text) = if total >= 0 {
            ("bg-success", "text-success")
        } else {
            ("bg-error", "text-error")
        };
        let columns = if nested {
            "sm:grid-cols-[minmax(7rem,11rem)_minmax(0,1fr)_8rem] py-1"
        } else {
            "sm:grid-cols-[minmax(8rem,12rem)_minmax(0,1fr)_8rem] py-1.5"
        };
        let state = if is_selected {
            "bg-primary/10 ring-1 ring-primary/30"
        } else {
            "hover:bg-base-200"
        };
        rsx! {
            button {
                key: "{id}",
                r#type: "button",
                class: "grid w-full grid-cols-1 {columns} sm:items-center gap-1 sm:gap-3 rounded px-2 text-left transition-colors {state}",
                onclick: move |_| on_select.call((!is_selected).then(|| id.clone())),
                span { class: if nested { "truncate text-sm opacity-90" } else { "truncate text-sm font-medium" },
                    "{name}"
                }
                div { class: "bg-base-200 rounded-full h-2",
                    div { class: "h-2 rounded-full {bar}", style: "width: {width:.1}%" }
                }
                span { class: "{text} font-mono text-sm text-right", "{format_money(total, &currency)}" }
            }
        }
    };
    rsx! {
        ul { class: "space-y-2",
            {rows.iter().map(|row| {
                let id = row.category_id.clone().unwrap_or_else(|| UNCATEGORIZED_FILTER.into());
                rsx! {
                    li { key: "{id}",
                        {bar(id.clone(), row.name.clone(), row.total, false)}
                        if !row.children.is_empty() {
                            div { class: "ml-4 border-l border-base-300/70 pl-3 space-y-1 mt-1",
                                {row.children.iter().map(|c| bar(c.category_id.clone(), c.name.clone(), c.total, true))}
                            }
                        }
                    }
                }
            })}
        }
    }
}

#[component]
fn TransactionFormModal(
    initial: Option<TransactionResponse>,
    accounts: Vec<AccountResponse>,
    #[props(default)] preferred_account: String,
    categories: Vec<FinanceCategoryResponse>,
    on_close: EventHandler<()>,
    on_saved: EventHandler<()>,
) -> Element {
    let editing = initial.is_some();
    // Its date and amount follow from the balance check.
    let is_adjustment = initial
        .as_ref()
        .is_some_and(|t| t.source_snapshot_id.is_some());
    let selectable: Vec<AccountResponse> = accounts
        .into_iter()
        .filter(|a| match &initial {
            Some(t) => a.id == t.account_id,
            None => a.archived_at.is_none(),
        })
        .collect();
    let mut created_categories: Signal<Vec<FinanceCategoryResponse>> = use_signal(Vec::new);
    let mut show_new_cat = use_signal(|| false);
    let mut new_cat_name = use_signal(String::new);
    let mut new_cat_busy = use_signal(|| false);
    let mut date = use_signal(|| {
        initial
            .as_ref()
            .map(|t| t.date.split('T').next().unwrap_or(&t.date).to_string())
            .unwrap_or_else(local_time::today)
    });
    let mut account_id = use_signal(|| {
        initial
            .as_ref()
            .map(|t| t.account_id.clone())
            .or_else(|| {
                selectable
                    .iter()
                    .find(|a| a.id == preferred_account)
                    .or(selectable.first())
                    .map(|a| a.id.clone())
            })
            .unwrap_or_default()
    });
    let mut amount = use_signal(|| {
        initial
            .as_ref()
            .map(|t| format_money_input(t.amount_minor))
            .unwrap_or_default()
    });
    let mut description = use_signal(|| {
        initial
            .as_ref()
            .map(|t| t.description.clone())
            .unwrap_or_default()
    });
    let mut category_id = use_signal(|| {
        initial
            .as_ref()
            .and_then(|t| t.category_id.clone())
            .unwrap_or_default()
    });
    let mut notes = use_signal(|| {
        initial
            .as_ref()
            .and_then(|t| t.notes.clone())
            .unwrap_or_default()
    });
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut saving = use_signal(|| false);
    let initial_id = initial.as_ref().map(|t| t.id.clone());
    let account_locked = editing;

    rsx! {
        div { class: "modal modal-open",
            div { class: "modal-box max-w-md",
                h3 { class: "font-bold text-lg mb-3",
                    if editing { "Edit transaction" } else { "Add transaction" }
                }
                if let Some(e) = error() {
                    div { class: "alert alert-error mb-3 text-sm", "{e}" }
                }
                div { class: "form-control",
                    label { class: "label", span { class: "label-text", "Date" } }
                    input {
                        r#type: "date",
                        class: "input input-bordered",
                        disabled: is_adjustment,
                        value: "{date}",
                        oninput: move |e| date.set(e.value()),
                    }
                }
                div { class: "form-control mt-2",
                    label { class: "label", span { class: "label-text", "Account" } }
                    select {
                        class: "select select-bordered",
                        disabled: account_locked,
                        onchange: move |e| account_id.set(e.value()),
                        {selectable.iter().map(|a| rsx! {
                            option {
                                key: "{a.id}",
                                value: "{a.id}",
                                selected: account_id() == a.id,
                                "{a.name} ({a.currency})"
                            }
                        })}
                    }
                }
                div { class: "form-control mt-2",
                    label { class: "label",
                        span { class: "label-text", "Amount" }
                        span { class: "label-text-alt opacity-60", if is_adjustment { "set by the balance check" } else { "minus for expenses" } }
                    }
                    input {
                        class: "input input-bordered",
                        placeholder: "-12.50",
                        disabled: is_adjustment,
                        value: "{amount}",
                        oninput: move |e| amount.set(e.value()),
                    }
                }
                div { class: "form-control mt-2",
                    label { class: "label", span { class: "label-text", "Description" } }
                    input {
                        class: "input input-bordered",
                        value: "{description}",
                        oninput: move |e| description.set(e.value()),
                    }
                }
                div { class: "form-control mt-2",
                    label { class: "label",
                        span { class: "label-text", "Category" }
                        if !show_new_cat() {
                            button {
                                r#type: "button",
                                class: "label-text-alt link link-primary",
                                onclick: move |_| { new_cat_name.set(String::new()); show_new_cat.set(true); },
                                "+ New category"
                            }
                        }
                    }
                    if show_new_cat() {
                        div { class: "join w-full",
                            input {
                                class: "input input-bordered join-item flex-1",
                                placeholder: "Category name",
                                value: "{new_cat_name}",
                                oninput: move |e| new_cat_name.set(e.value()),
                            }
                            button {
                                r#type: "button",
                                class: "btn join-item",
                                disabled: new_cat_busy() || new_cat_name().trim().is_empty(),
                                onclick: move |_| {
                                    new_cat_busy.set(true);
                                    let name = new_cat_name().trim().to_string();
                                    spawn(async move {
                                        let req = CreateFinanceCategoryRequest {
                                            name,
                                            parent_id: None,
                                            colour: None,
                                        };
                                        match use_finance::create_category(&req).await {
                                            Ok(c) => {
                                                let new_id = c.id.clone();
                                                created_categories.with_mut(|v| v.push(c));
                                                category_id.set(new_id);
                                                show_new_cat.set(false);
                                            }
                                            Err(e) => error.set(Some(e)),
                                        }
                                        new_cat_busy.set(false);
                                    });
                                },
                                if new_cat_busy() { "…" } else { "Create" }
                            }
                            button {
                                r#type: "button",
                                class: "btn btn-ghost join-item",
                                onclick: move |_| show_new_cat.set(false),
                                "Cancel"
                            }
                        }
                    } else {
                        select {
                            class: "select select-bordered",
                            onchange: move |e| category_id.set(e.value()),
                            option { value: "", selected: category_id().is_empty(), "(uncategorized)" }
                            for (id, label) in category_options(&with_created(&categories, &created_categories())) {
                                option { key: "{id}", value: "{id}", selected: category_id() == id, "{label}" }
                            }
                        }
                    }
                }
                div { class: "form-control mt-2",
                    label { class: "label", span { class: "label-text", "Notes" } }
                    textarea {
                        class: "textarea textarea-bordered",
                        rows: 2,
                        value: "{notes}",
                        oninput: move |e| notes.set(e.value()),
                    }
                }
                div { class: "modal-action",
                    button { class: "btn btn-ghost", onclick: move |_| on_close.call(()), "Cancel" }
                    button {
                        class: "btn btn-primary",
                        disabled: saving(),
                        onclick: move |_| {
                            let id_opt = initial_id.clone();
                            spawn(async move {
                                error.set(None);
                                saving.set(true);
                                let amount_minor = match parse_money(&amount()) {
                                    Ok(0) if !editing => { error.set(Some("Enter an amount other than zero".into())); saving.set(false); return; }
                                    Ok(v) => v,
                                    Err(e) => { error.set(Some(e)); saving.set(false); return; }
                                };
                                let cat = category_id();
                                let cat_opt = if cat.is_empty() { None } else { Some(cat) };
                                let notes_val = notes();
                                let notes_opt = if notes_val.trim().is_empty() { None } else { Some(notes_val) };
                                let result = if let Some(id) = id_opt {
                                    let req = UpdateTransactionRequest {
                                        date: Some(date()),
                                        amount_minor: Some(amount_minor),
                                        description: Some(description()),
                                        category_id: Some(Some(cat_opt.unwrap_or_default())),
                                        notes: Some(Some(notes_opt.unwrap_or_default())),
                                    };
                                    use_finance::update_transaction(&id, &req).await.map(|_| ())
                                } else {
                                    let req = CreateTransactionRequest {
                                        account_id: account_id(),
                                        date: date(),
                                        amount_minor,
                                        description: description(),
                                        category_id: cat_opt,
                                        notes: notes_opt,
                                    };
                                    use_finance::create_transaction(&req).await.map(|_| ())
                                };
                                match result {
                                    Ok(_) => on_saved.call(()),
                                    Err(e) => { error.set(Some(e)); saving.set(false); }
                                }
                            });
                        },
                        if saving() { "Saving…" } else { "Save" }
                    }
                }
            }
        }
    }
}

#[component]
fn ImportCsvModal(
    accounts: Vec<AccountResponse>,
    on_close: EventHandler<()>,
    on_imported: EventHandler<()>,
) -> Element {
    let mut schemas: Signal<Vec<ImportSchemaResponse>> = use_signal(Vec::new);
    let accounts: Vec<AccountResponse> = accounts
        .into_iter()
        .filter(|a| a.archived_at.is_none())
        .collect();
    // Empty means "match by IBAN" if the schema can do that, else "not chosen".
    // Never preselected: a file in the wrong account is tedious to undo.
    let mut account_id = use_signal(String::new);
    let latest_file = use_latest();
    let mut schema_id = use_signal(String::new);
    let mut file_name: Signal<Option<String>> = use_signal(|| None);
    let mut file_bytes: Signal<Option<Vec<u8>>> = use_signal(|| None);
    let mut submitting = use_signal(|| false);
    let mut result: Signal<Option<ImportCsvResponse>> = use_signal(|| None);
    let mut error: Signal<Option<String>> = use_signal(|| None);

    use_effect(move || {
        spawn(async move {
            match use_finance::list_import_schemas().await {
                Ok(s) => {
                    if let Some(first) = s.first() {
                        if schema_id.peek().is_empty() {
                            schema_id.set(first.id.clone());
                        }
                    }
                    schemas.set(s);
                }
                Err(e) => error.set(Some(e)),
            }
        });
    });

    let on_file_change = move |evt: Event<FormData>| {
        let files = evt.files();
        let Some(file) = files.into_iter().next() else {
            return;
        };
        file_name.set(Some(file.name()));
        file_bytes.set(None);
        error.set(None);
        let ticket = latest_file.start();
        spawn(async move {
            let content = file.read_bytes().await;
            if !latest_file.is(ticket) {
                return;
            }
            match content {
                Ok(bytes) => file_bytes.set(Some(bytes.to_vec())),
                Err(e) => error.set(Some(format!("Failed to read file: {e}"))),
            }
        });
    };

    let supports_auto = schemas()
        .iter()
        .any(|s| s.id == schema_id() && s.iban_column.is_some());
    let account_missing = account_id().is_empty() && !supports_auto;
    let accounts_clone = accounts.clone();
    let submit = move |_| {
        if submitting() {
            return;
        }
        let acc = account_id();
        let sch = schema_id();
        let Some(bytes) = file_bytes() else {
            error.set(Some("Choose a CSV file first".into()));
            return;
        };
        let name = file_name().unwrap_or_else(|| "import.csv".to_string());
        if sch.is_empty() {
            error.set(Some("Pick a schema".into()));
            return;
        }
        submitting.set(true);
        error.set(None);
        spawn(async move {
            match use_finance::import_csv(&acc, &sch, &name, bytes).await {
                Ok(resp) => result.set(Some(resp)),
                Err(e) => error.set(Some(e)),
            }
            submitting.set(false);
        });
    };

    rsx! {
        div { class: "modal modal-open",
            div { class: "modal-box max-w-lg",
                h3 { class: "font-bold text-lg mb-3", "Import transactions from CSV" }

                if let Some(r) = result() {
                    div { class: if r.errors > 0 { "alert alert-warning mb-3" } else { "alert alert-success mb-3" },
                        div {
                            div { class: "font-medium",
                                if r.errors > 0 { "Import finished with row errors" } else { "Import complete" }
                            }
                            div { class: "text-sm opacity-80",
                                "Imported: {r.imported} · Skipped (duplicates): {r.skipped} · Errors: {r.errors}"
                            }
                            if let Some(acc) = r.auto_created_account.as_ref() {
                                div { class: "text-sm mt-1",
                                    "Auto-created account "
                                    span { class: "font-medium", "{acc.name}" }
                                    " ({acc.currency})"
                                }
                            }
                        }
                    }
                    if !r.error_details.is_empty() {
                        div { class: "mb-3",
                            div { class: "font-medium text-sm mb-1", "Row errors (first {r.error_details.len()}):" }
                            ul { class: "text-xs opacity-80 max-h-32 overflow-y-auto",
                                {r.error_details.iter().map(|e| rsx! {
                                    li { key: "{e.line}", "line {e.line}: {e.message}" }
                                })}
                            }
                        }
                    }
                    div { class: "modal-action",
                        button {
                            class: "btn btn-primary",
                            onclick: move |_| on_imported.call(()),
                            "Done"
                        }
                    }
                } else {
                    if let Some(e) = error() {
                        div { class: "alert alert-error mb-3", "{e}" }
                    }
                    div { class: "form-control mb-3",
                        label { class: "label", span { class: "label-text", "Schema" } }
                        select {
                            class: "select select-bordered",
                            disabled: schemas().is_empty(),
                            onchange: move |e| schema_id.set(e.value()),
                            {schemas().iter().map(|s| rsx! {
                                option { key: "{s.id}", value: "{s.id}", selected: schema_id() == s.id, "{s.name}" }
                            })}
                        }
                    }
                    {
                        rsx! {
                            div { class: "form-control mb-3",
                                label { class: "label",
                                    span { class: "label-text", "Account" }
                                    if supports_auto {
                                        span { class: "label-text-alt opacity-60", "optional — auto-matched by IBAN" }
                                    }
                                }
                                select {
                                    class: "select select-bordered",

                                    onchange: move |e| account_id.set(e.value()),
                                    option {
                                        value: "",
                                        selected: account_id().is_empty(),
                                        if supports_auto { "Auto (match by IBAN, or create)" } else { "Choose an account" }
                                    }
                                    {accounts_clone.iter().map(|a| rsx! {
                                        option {
                                            key: "{a.id}",
                                            value: "{a.id}",
                                            selected: account_id() == a.id,
                                            "{a.name} ({a.currency})"
                                        }
                                    })}
                                }
                            }
                        }
                    }
                    div { class: "form-control mb-3",
                        label { class: "label", span { class: "label-text", "CSV file" } }
                        input {
                            r#type: "file",
                            class: "file-input file-input-bordered",
                            accept: ".csv,text/csv",
                            onchange: on_file_change,
                        }
                        if let Some(n) = file_name() {
                            label { class: "label",
                                span { class: "label-text-alt opacity-70", "Selected: {n}" }
                            }
                        }
                    }
                    div { class: "modal-action",
                        button {
                            class: "btn",
                            onclick: move |_| on_close.call(()),
                            "Cancel"
                        }
                        button {
                            class: "btn btn-primary",
                            disabled: submitting() || file_bytes().is_none() || account_missing,
                            onclick: submit,
                            if submitting() { "Importing…" } else { "Import" }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn SchemasTab() -> Element {
    let mut schemas: Signal<Vec<ImportSchemaResponse>> = use_signal(Vec::new);
    let mut loading = use_signal(|| true);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut refresh = use_signal(|| 0u32);
    let mut show_create = use_signal(|| false);
    let mut edit_target: Signal<Option<ImportSchemaResponse>> = use_signal(|| None);
    let mut delete_target: DeleteTarget = use_signal(|| None);

    use_effect(move || {
        let _ = refresh();
        spawn(async move {
            loading.set(true);
            match use_finance::list_import_schemas().await {
                Ok(list) => {
                    schemas.set(list);
                    error.set(None);
                }
                Err(e) => error.set(Some(e)),
            }
            loading.set(false);
        });
    });

    rsx! {
        div { class: "flex justify-between items-center mb-4",
            h2 { class: "text-xl font-semibold", "Import schemas" }
            button {
                class: "btn btn-primary btn-sm",
                onclick: move |_| show_create.set(true),
                "New schema"
            }
        }
        if let Some(e) = error() {
            div { class: "alert alert-error mb-3", "{e}" }
        }
        if loading() && schemas().is_empty() {
            div { class: "flex justify-center py-8", span { class: "loading loading-spinner loading-lg" } }
        } else if schemas().is_empty() {
            div { class: "text-center py-10 opacity-60",
                p { "No schemas yet." }
            }
        } else {
            div { class: "overflow-x-auto",
                table { class: "table table-zebra",
                    thead { tr {
                        th { "Name" }
                        th { class: "hidden md:table-cell", "Encoding" }
                        th { class: "hidden md:table-cell", "Delimiter" }
                        th { class: "hidden md:table-cell", "Decimal" }
                        th { "" }
                    } }
                    tbody {
                        {schemas().iter().map(|s| {
                            let s_edit = s.clone();
                            let s_id_clone = s.id.clone();
                            let s_delete = (s.id.clone(), s.name.clone());
                            let is_builtin = s.is_builtin;
                            rsx! {
                                tr { key: "{s.id}",
                                    td {
                                        span { "{s.name}" }
                                        if is_builtin {
                                            span { class: "badge badge-ghost badge-sm ml-2", "built-in" }
                                        }
                                    }
                                    td { class: "hidden md:table-cell opacity-60", "{s.encoding}" }
                                    td { class: "hidden md:table-cell opacity-60 font-mono text-xs", "{s.delimiter}" }
                                    td { class: "hidden md:table-cell opacity-60", "{s.decimal_separator}" }
                                    td { class: "text-right whitespace-nowrap",
                                        if !is_builtin {
                                            button {
                                                class: "btn btn-ghost btn-xs",
                                                onclick: move |_| edit_target.set(Some(s_edit.clone())),
                                                "Edit"
                                            }
                                        }
                                        button {
                                            class: "btn btn-ghost btn-xs",
                                            onclick: move |_| {
                                                let id = s_id_clone.clone();
                                                spawn(async move {
                                                    match use_finance::clone_import_schema(&id).await {
                                                        Ok(_) => refresh += 1,
                                                        Err(e) => error.set(Some(e)),
                                                    }
                                                });
                                            },
                                            "Clone"
                                        }
                                        if !is_builtin {
                                            button {
                                                class: "btn btn-ghost btn-xs text-error",
                                                onclick: move |_| delete_target.set(Some(s_delete.clone())),
                                                "Delete"
                                            }
                                        }
                                    }
                                }
                            }
                        })}
                    }
                }
            }
        }
        if let Some((id, name)) = delete_target() {
            ConfirmDialog {
                title: "Delete schema?",
                text: format!("\"{name}\" will be deleted. Transactions imported with it stay."),
                confirm: "Delete",
                on_confirm: move |_| {
                    let id = id.clone();
                    spawn(async move {
                        match use_finance::delete_import_schema(&id).await {
                            Ok(_) => refresh += 1,
                            Err(e) => error.set(Some(e)),
                        }
                    });
                },
                on_close: move |_| delete_target.set(None),
            }
        }
        if show_create() {
            SchemaFormModal {
                initial: None,
                on_close: move |_| show_create.set(false),
                on_saved: move |_| { show_create.set(false); refresh += 1; },
            }
        }
        if let Some(s) = edit_target() {
            SchemaFormModal {
                key: "{s.id}",
                initial: Some(s.clone()),
                on_close: move |_| edit_target.set(None),
                on_saved: move |_| { edit_target.set(None); refresh += 1; },
            }
        }
    }
}

#[component]
fn SchemaFormModal(
    initial: Option<ImportSchemaResponse>,
    on_close: EventHandler<()>,
    on_saved: EventHandler<()>,
) -> Element {
    let is_edit = initial.is_some();
    let editing_id = initial.as_ref().map(|s| s.id.clone());

    let mut name = use_signal(|| initial.as_ref().map(|s| s.name.clone()).unwrap_or_default());
    let mut delimiter = use_signal(|| {
        initial
            .as_ref()
            .map(|s| s.delimiter.clone())
            .unwrap_or_else(|| ",".into())
    });
    let mut encoding = use_signal(|| {
        initial
            .as_ref()
            .map(|s| s.encoding.clone())
            .unwrap_or_else(|| "utf-8".into())
    });
    let mut decimal_separator = use_signal(|| {
        initial
            .as_ref()
            .map(|s| s.decimal_separator.clone())
            .unwrap_or_else(|| "dot".into())
    });
    let mut skip_header_rows = use_signal(|| {
        initial
            .as_ref()
            .map(|s| s.skip_header_rows)
            .unwrap_or(0)
            .to_string()
    });
    let mut has_headers = use_signal(|| initial.as_ref().map(|s| s.has_headers).unwrap_or(true));
    let mut date_column = use_signal(|| {
        initial
            .as_ref()
            .map(|s| s.date_column)
            .unwrap_or(0)
            .to_string()
    });
    let mut date_format = use_signal(|| {
        initial
            .as_ref()
            .map(|s| s.date_format.clone())
            .unwrap_or_else(|| "YYYY-MM-DD".into())
    });
    let mut amount_column = use_signal(|| {
        initial
            .as_ref()
            .map(|s| s.amount_column)
            .unwrap_or(0)
            .to_string()
    });
    let mut amount_sign_convention = use_signal(|| {
        initial
            .as_ref()
            .map(|s| s.amount_sign_convention.clone())
            .unwrap_or_else(|| "positive_credit".into())
    });
    let mut description_columns = use_signal(|| {
        initial
            .as_ref()
            .map(|s| {
                s.description_columns
                    .iter()
                    .map(|c| c.to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .unwrap_or_default()
    });
    let mut currency_source = use_signal(|| {
        initial
            .as_ref()
            .map(|s| s.currency_source.clone())
            .unwrap_or_else(|| "fixed".into())
    });
    let mut currency_column = use_signal(|| {
        initial
            .as_ref()
            .and_then(|s| s.currency_column)
            .map(|c| c.to_string())
            .unwrap_or_default()
    });
    let mut fixed_currency = use_signal(|| {
        initial
            .as_ref()
            .and_then(|s| s.fixed_currency.clone())
            .unwrap_or_else(|| "EUR".into())
    });
    let mut bank_ref_column = use_signal(|| {
        initial
            .as_ref()
            .and_then(|s| s.bank_ref_column)
            .map(|c| c.to_string())
            .unwrap_or_default()
    });
    let mut iban_column = use_signal(|| {
        initial
            .as_ref()
            .and_then(|s| s.iban_column)
            .map(|c| c.to_string())
            .unwrap_or_default()
    });
    let mut raw_category_column = use_signal(|| {
        initial
            .as_ref()
            .and_then(|s| s.raw_category_column)
            .map(|c| c.to_string())
            .unwrap_or_default()
    });

    let mut submitting = use_signal(|| false);
    let mut error: Signal<Option<String>> = use_signal(|| None);

    let submit = move |_| {
        if submitting() {
            return;
        }
        let parse_u32 = |s: &str| -> Result<u32, String> {
            s.trim()
                .parse::<u32>()
                .map_err(|_| format!("`{s}` must be a non-negative integer"))
        };
        let parse_opt_u32 = |s: &str| -> Result<Option<u32>, String> {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                parse_u32(trimmed).map(Some)
            }
        };
        let parse_desc = |s: &str| -> Result<Vec<u32>, String> {
            s.split(',')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(|p| {
                    p.parse::<u32>()
                        .map_err(|_| format!("`{p}` is not a column index"))
                })
                .collect()
        };

        let req = match (|| -> Result<uncloud_common::ImportSchemaRequest, String> {
            Ok(uncloud_common::ImportSchemaRequest {
                name: name(),
                delimiter: delimiter(),
                encoding: encoding(),
                decimal_separator: decimal_separator(),
                skip_header_rows: parse_u32(&skip_header_rows())?,
                has_headers: has_headers(),
                date_column: parse_u32(&date_column())?,
                date_format: date_format(),
                amount_column: parse_u32(&amount_column())?,
                amount_sign_convention: amount_sign_convention(),
                description_columns: parse_desc(&description_columns())?,
                currency_source: currency_source(),
                currency_column: parse_opt_u32(&currency_column())?,
                fixed_currency: if fixed_currency().trim().is_empty() {
                    None
                } else {
                    Some(fixed_currency().trim().to_string())
                },
                bank_ref_column: parse_opt_u32(&bank_ref_column())?,
                iban_column: parse_opt_u32(&iban_column())?,
                raw_category_column: parse_opt_u32(&raw_category_column())?,
            })
        })() {
            Ok(r) => r,
            Err(e) => {
                error.set(Some(e));
                return;
            }
        };

        submitting.set(true);
        error.set(None);
        let editing_id = editing_id.clone();
        spawn(async move {
            let result = match editing_id {
                Some(id) => use_finance::update_import_schema(&id, &req).await,
                None => use_finance::create_import_schema(&req).await,
            };
            match result {
                Ok(_) => on_saved.call(()),
                Err(e) => error.set(Some(e)),
            }
            submitting.set(false);
        });
    };

    rsx! {
        div { class: "modal modal-open",
            div { class: "modal-box max-w-2xl",
                h3 { class: "font-bold text-lg mb-3",
                    if is_edit { "Edit schema" } else { "New schema" }
                }
                if let Some(e) = error() {
                    div { class: "alert alert-error mb-3", "{e}" }
                }

                div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
                    div { class: "form-control md:col-span-2",
                        label { class: "label", span { class: "label-text", "Name" } }
                        input {
                            class: "input input-bordered",
                            r#type: "text",
                            value: "{name}",
                            oninput: move |e| name.set(e.value()),
                        }
                    }
                    div { class: "form-control",
                        label { class: "label", span { class: "label-text", "Encoding" } }
                        input {
                            class: "input input-bordered",
                            r#type: "text",
                            value: "{encoding}",
                            placeholder: "utf-8, windows-1252, …",
                            oninput: move |e| encoding.set(e.value()),
                        }
                    }
                    div { class: "form-control",
                        label { class: "label", span { class: "label-text", "Delimiter" } }
                        input {
                            class: "input input-bordered font-mono",
                            r#type: "text",
                            maxlength: "1",
                            value: "{delimiter}",
                            oninput: move |e| delimiter.set(e.value()),
                        }
                    }
                    div { class: "form-control",
                        label { class: "label", span { class: "label-text", "Decimal separator" } }
                        select {
                            class: "select select-bordered",
                            onchange: move |e| decimal_separator.set(e.value()),
                            option { value: "dot", selected: decimal_separator() == "dot", "Dot (1,234.56)" }
                            option { value: "comma", selected: decimal_separator() == "comma", "Comma (1.234,56)" }
                        }
                    }
                    div { class: "form-control",
                        label { class: "label",
                            span { class: "label-text", "Skip header rows" }
                        }
                        input {
                            class: "input input-bordered",
                            r#type: "number",
                            min: "0",
                            value: "{skip_header_rows}",
                            oninput: move |e| skip_header_rows.set(e.value()),
                        }
                    }
                    div { class: "form-control",
                        label { class: "label cursor-pointer",
                            span { class: "label-text", "First row is a header" }
                            input {
                                r#type: "checkbox",
                                class: "checkbox",
                                checked: "{has_headers}",
                                oninput: move |e| has_headers.set(e.checked()),
                            }
                        }
                    }
                    div { class: "form-control",
                        label { class: "label", span { class: "label-text", "Date column (0-based)" } }
                        input {
                            class: "input input-bordered",
                            r#type: "number",
                            min: "0",
                            value: "{date_column}",
                            oninput: move |e| date_column.set(e.value()),
                        }
                    }
                    div { class: "form-control",
                        label { class: "label", span { class: "label-text", "Date format" } }
                        select {
                            class: "select select-bordered",
                            onchange: move |e| date_format.set(e.value()),
                            option { value: "DD.MM.YY", selected: date_format() == "DD.MM.YY", "DD.MM.YY (German)" }
                            option { value: "DD.MM.YYYY", selected: date_format() == "DD.MM.YYYY", "DD.MM.YYYY" }
                            option { value: "DD/MM/YYYY", selected: date_format() == "DD/MM/YYYY", "DD/MM/YYYY" }
                            option { value: "MM/DD/YYYY", selected: date_format() == "MM/DD/YYYY", "MM/DD/YYYY (US)" }
                            option { value: "YYYY-MM-DD", selected: date_format() == "YYYY-MM-DD", "YYYY-MM-DD (ISO)" }
                            option { value: "YYYY-MM-DD HH:MM:SS", selected: date_format() == "YYYY-MM-DD HH:MM:SS", "YYYY-MM-DD HH:MM:SS" }
                        }
                    }
                    div { class: "form-control",
                        label { class: "label", span { class: "label-text", "Amount column" } }
                        input {
                            class: "input input-bordered",
                            r#type: "number",
                            min: "0",
                            value: "{amount_column}",
                            oninput: move |e| amount_column.set(e.value()),
                        }
                    }
                    div { class: "form-control",
                        label { class: "label", span { class: "label-text", "Amount sign convention" } }
                        select {
                            class: "select select-bordered",
                            onchange: move |e| amount_sign_convention.set(e.value()),
                            option { value: "positive_credit", selected: amount_sign_convention() == "positive_credit", "Positive = credit (money in)" }
                            option { value: "positive_debit", selected: amount_sign_convention() == "positive_debit", "Positive = debit (money out)" }
                        }
                    }
                    div { class: "form-control md:col-span-2",
                        label { class: "label",
                            span { class: "label-text", "Description columns" }
                            span { class: "label-text-alt opacity-60", "comma-separated, joined with \" / \"" }
                        }
                        input {
                            class: "input input-bordered",
                            r#type: "text",
                            placeholder: "e.g. 11,4",
                            value: "{description_columns}",
                            oninput: move |e| description_columns.set(e.value()),
                        }
                    }
                    div { class: "form-control",
                        label { class: "label", span { class: "label-text", "Currency source" } }
                        select {
                            class: "select select-bordered",
                            onchange: move |e| currency_source.set(e.value()),
                            option { value: "column", selected: currency_source() == "column", "From column" }
                            option { value: "fixed", selected: currency_source() == "fixed", "Fixed value" }
                        }
                    }
                    if currency_source() == "column" {
                        div { class: "form-control",
                            label { class: "label", span { class: "label-text", "Currency column" } }
                            input {
                                class: "input input-bordered",
                                r#type: "number",
                                min: "0",
                                value: "{currency_column}",
                                oninput: move |e| currency_column.set(e.value()),
                            }
                        }
                    } else {
                        div { class: "form-control",
                            label { class: "label", span { class: "label-text", "Fixed currency" } }
                            input {
                                class: "input input-bordered uppercase",
                                r#type: "text",
                                maxlength: "3",
                                value: "{fixed_currency}",
                                oninput: move |e| fixed_currency.set(e.value()),
                            }
                        }
                    }
                    div { class: "form-control",
                        label { class: "label",
                            span { class: "label-text", "Bank reference column" }
                            span { class: "label-text-alt opacity-60", "optional" }
                        }
                        input {
                            class: "input input-bordered",
                            r#type: "text",
                            placeholder: "leave blank to hash whole row",
                            value: "{bank_ref_column}",
                            oninput: move |e| bank_ref_column.set(e.value()),
                        }
                    }
                    div { class: "form-control",
                        label { class: "label",
                            span { class: "label-text", "IBAN column" }
                            span { class: "label-text-alt opacity-60", "optional" }
                        }
                        input {
                            class: "input input-bordered",
                            r#type: "text",
                            placeholder: "for account auto-create",
                            value: "{iban_column}",
                            oninput: move |e| iban_column.set(e.value()),
                        }
                    }
                    div { class: "form-control",
                        label { class: "label",
                            span { class: "label-text", "Raw category column" }
                            span { class: "label-text-alt opacity-60", "optional" }
                        }
                        input {
                            class: "input input-bordered",
                            r#type: "text",
                            placeholder: "bank-supplied transaction type",
                            value: "{raw_category_column}",
                            oninput: move |e| raw_category_column.set(e.value()),
                        }
                    }
                }

                div { class: "modal-action",
                    button {
                        class: "btn btn-ghost",
                        onclick: move |_| on_close.call(()),
                        "Cancel"
                    }
                    button {
                        class: "btn btn-primary",
                        disabled: submitting(),
                        onclick: submit,
                        if submitting() { "Saving…" } else if is_edit { "Save" } else { "Create" }
                    }
                }
            }
        }
    }
}

#[component]
fn ImportsTab() -> Element {
    let mut runs: Signal<Vec<ImportRunResponse>> = use_signal(Vec::new);
    let mut schemas: Signal<HashMap<String, String>> = use_signal(HashMap::new);
    let mut accounts: Signal<Vec<AccountResponse>> = use_signal(Vec::new);
    let mut loading = use_signal(|| true);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut refresh = use_signal(|| 0u32);
    let mut reverting: Signal<Option<String>> = use_signal(|| None);
    let mut show_import = use_signal(|| false);
    let mut revert_target: DeleteTarget = use_signal(|| None);

    use_effect(move || {
        let _ = refresh();
        spawn(async move {
            loading.set(true);
            error.set(None);

            match use_finance::list_import_runs().await {
                Ok(list) => runs.set(list),
                Err(e) => error.set(Some(e)),
            }
            if let Ok(list) = use_finance::list_import_schemas().await {
                schemas.set(list.into_iter().map(|s| (s.id, s.name)).collect());
            }
            if let Ok(list) = use_finance::list_accounts().await {
                accounts.set(list);
            }
            loading.set(false);
        });
    });

    let account_lookup = use_memo(move || {
        accounts()
            .into_iter()
            .map(|a| (a.id, a.name))
            .collect::<HashMap<String, String>>()
    });

    rsx! {
        div { class: "flex justify-between items-center mb-4",
            h2 { class: "text-xl font-semibold", "Imports" }
            button {
                class: "btn btn-primary btn-sm",
                onclick: move |_| show_import.set(true),
                "Import CSV"
            }
        }
        if let Some(e) = error() {
            div { class: "alert alert-error mb-3", "{e}" }
        }
        if loading() && runs().is_empty() {
            div { class: "flex justify-center py-8",
                span { class: "loading loading-spinner loading-lg" }
            }
        } else if runs().is_empty() {
            div { class: "text-center py-10 opacity-60",
                p { "No imports yet." }
                p { class: "text-sm mt-2", "Imported CSV files will appear here so you can revert any run that turned out to be a mistake." }
            }
        } else {
            div { class: "overflow-x-auto",
                table { class: "table table-zebra table-sm sm:table-md",
                    thead { tr {
                        th { "When" }
                        th { "File" }
                        th { class: "hidden md:table-cell", "Account" }
                        th { class: "hidden md:table-cell", "Schema" }
                        th { class: "hidden sm:table-cell text-right", "Created" }
                        th { class: "hidden md:table-cell text-right", "Skipped" }
                        th { class: "hidden md:table-cell text-right", "Errors" }
                        th { "Status" }
                        th { "" }
                    } }
                    tbody {
                        {runs().iter().map(|r| {
                            let when = local_time::date_time(&r.created_at);
                            let question = format!(
                                "Reverting \"{}\" deletes transactions that belong only to this import. You’ll keep entries that you also added by hand or that another active import contains.",
                                r.source.filename,
                            );
                            let account_name = account_lookup().get(&r.account_id).cloned().unwrap_or_else(|| "—".into());
                            let schema_name = schemas().get(&r.schema_id).cloned().unwrap_or_else(|| "—".into());
                            let status = r.status.clone();
                            let run_id = r.id.clone();
                            let pending = status == "pending";
                            let busy = reverting().as_deref() == Some(run_id.as_str());
                            rsx! {
                                tr { key: "{r.id}",
                                    td { class: "sm:whitespace-nowrap",
                                            "{when}"
                                            if !pending { div { class: "sm:hidden text-xs opacity-70", "{r.summary.created} created" } }
                                        }
                                    td { class: "max-w-[8rem] md:max-w-xs truncate", title: "{r.source.filename}", "{r.source.filename}" }
                                    td { class: "hidden md:table-cell", "{account_name}" }
                                    td { class: "hidden md:table-cell opacity-70", "{schema_name}" }
                                    if pending {
                                        td { class: "hidden sm:table-cell text-right", "—" }
                                        td { class: "hidden md:table-cell text-right", "—" }
                                        td { class: "hidden md:table-cell text-right", "—" }
                                    } else {
                                        td { class: "hidden sm:table-cell text-right", "{r.summary.created}" }
                                        td { class: "hidden md:table-cell text-right opacity-70", "{r.summary.skipped_duplicate}" }
                                        td {
                                            class: if r.summary.errored > 0 { "hidden md:table-cell text-right text-error" } else { "hidden md:table-cell text-right opacity-70" },
                                            "{r.summary.errored}"
                                        }
                                    }
                                    td {
                                        if pending {
                                            span { class: "badge badge-warning badge-sm", "pending" }
                                        } else if status == "applied" {
                                            span { class: "badge badge-success badge-sm", "applied" }
                                        } else {
                                            span { class: "badge badge-ghost badge-sm", "reverted" }
                                        }
                                    }
                                    td { class: "text-right whitespace-nowrap",
                                        if pending || status == "applied" {
                                            button {
                                                class: "btn btn-ghost btn-xs text-error",
                                                disabled: busy,
                                                onclick: move |_| revert_target.set(Some((run_id.clone(), question.clone()))),
                                                if busy { "Reverting…" } else { "Revert" }
                                            }
                                        }
                                    }
                                }
                            }
                        })}
                    }
                }
            }
        }
        if let Some((id, question)) = revert_target() {
            ConfirmDialog {
                title: "Revert import?",
                text: question,
                confirm: "Revert",
                on_confirm: move |_| {
                    let id = id.clone();
                    reverting.set(Some(id.clone()));
                    spawn(async move {
                        match use_finance::revert_import_run(&id).await {
                            Ok(_) => refresh += 1,
                            Err(e) => error.set(Some(e)),
                        }
                        reverting.set(None);
                    });
                },
                on_close: move |_| revert_target.set(None),
            }
        }
        if show_import() {
            ImportCsvModal {
                accounts: accounts(),
                on_close: move |_| { show_import.set(false); refresh += 1; },
                on_imported: move |_| { show_import.set(false); refresh += 1; },
            }
        }
    }
}

#[component]
fn ReconcileModal(
    account: AccountResponse,
    /// A past check changed, and with it the balance.
    on_changed: EventHandler<()>,
    on_close: EventHandler<()>,
    on_done: EventHandler<()>,
) -> Element {
    let today = local_time::today();
    let mut on_date = use_signal(|| today.clone());
    let mut actual = use_signal(String::new);
    let mut note = use_signal(String::new);
    let mut preview: Signal<Option<ReconcilePreviewResponse>> = use_signal(|| None);
    let mut snapshots: Signal<Vec<BalanceSnapshotResponse>> = use_signal(Vec::new);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut busy = use_signal(|| false);
    let mut refresh = use_signal(|| 0u32);
    let mut delete_target: DeleteTarget = use_signal(|| None);
    let mut snapshot_changed = move || {
        refresh += 1;
        preview.set(None);
        on_changed.call(());
    };

    let acc_id = account.id.clone();
    let currency = account.currency.clone();

    let acc_id_for_snaps = acc_id.clone();
    use_effect(move || {
        let _ = refresh();
        let id = acc_id_for_snaps.clone();
        spawn(async move {
            match use_finance::list_account_snapshots(&id).await {
                Ok(list) => snapshots.set(list),
                Err(e) => error.set(Some(e)),
            }
        });
    });

    let acc_id_preview = acc_id.clone();
    let do_preview = move |_| {
        let id = acc_id_preview.clone();
        if busy() {
            return;
        }
        let actual_minor = match parse_money(&actual()) {
            Ok(v) => v,
            Err(e) => {
                error.set(Some(e));
                return;
            }
        };
        let req = ReconcileRequest {
            on_date: on_date(),
            actual_balance_minor: actual_minor,
            note: None,
        };
        busy.set(true);
        error.set(None);
        spawn(async move {
            let result = use_finance::reconcile_preview(&id, &req).await;
            let unchanged = *on_date.peek() == req.on_date
                && parse_money(&actual.peek()) == Ok(req.actual_balance_minor);
            match result {
                Ok(p) if unchanged => preview.set(Some(p)),
                Ok(_) => {}
                Err(e) => error.set(Some(e)),
            }
            busy.set(false);
        });
    };

    let acc_id_apply = acc_id.clone();
    let do_apply = move |_| {
        let id = acc_id_apply.clone();
        if busy() {
            return;
        }
        let actual_minor = match parse_money(&actual()) {
            Ok(v) => v,
            Err(e) => {
                error.set(Some(e));
                return;
            }
        };
        let note_str = note().trim().to_string();
        let req = ReconcileRequest {
            on_date: on_date(),
            actual_balance_minor: actual_minor,
            note: if note_str.is_empty() {
                None
            } else {
                Some(note_str)
            },
        };
        busy.set(true);
        error.set(None);
        spawn(async move {
            match use_finance::reconcile_apply(&id, &req).await {
                Ok(_) => on_done.call(()),
                Err(e) => {
                    error.set(Some(e));
                    busy.set(false);
                }
            }
        });
    };

    rsx! {
        div { class: "modal modal-open",
            div { class: "modal-box max-w-lg",
                h3 { class: "font-bold text-lg mb-1", "Reconcile {account.name}" }
                p { class: "text-sm opacity-70 mb-3",
                    "Enter the balance your bank statement shows on a given date. Uncloud creates an adjustment transaction to bridge any difference."
                }

                if let Some(e) = error() {
                    div { class: "alert alert-error mb-3", "{e}" }
                }

                div { class: "grid grid-cols-2 gap-3 mb-3",
                    div { class: "form-control",
                        label { class: "label", span { class: "label-text", "Statement date" } }
                        input {
                            r#type: "date",
                            class: "input input-bordered",
                            value: "{on_date}",
                            oninput: move |e| {
                                on_date.set(e.value());
                                preview.set(None);
                            },
                        }
                    }
                    div { class: "form-control",
                        label { class: "label",
                            span { class: "label-text", "Statement balance" }
                            span { class: "label-text-alt opacity-60", "{currency}" }
                        }
                        input {
                            r#type: "text",
                            class: "input input-bordered text-right font-mono",
                            placeholder: "0.00",
                            value: "{actual}",
                            oninput: move |e| {
                                actual.set(e.value());
                                preview.set(None);
                            },
                        }
                    }
                }
                div { class: "form-control mb-3",
                    label { class: "label", span { class: "label-text", "Note (optional)" } }
                    input {
                        class: "input input-bordered",
                        placeholder: "e.g. fee not yet booked",
                        value: "{note}",
                        oninput: move |e| note.set(e.value()),
                    }
                }

                if let Some(p) = preview() {
                    div { class: "stats shadow w-full mb-3 text-sm",
                        div { class: "stat py-2",
                            div { class: "stat-title text-xs", "Computed" }
                            div { class: "stat-value text-base font-mono", "{format_money(p.computed_minor, &currency)}" }
                        }
                        div { class: "stat py-2",
                            div { class: "stat-title text-xs", "Statement" }
                            div { class: "stat-value text-base font-mono", "{format_money(p.actual_minor, &currency)}" }
                        }
                        div { class: "stat py-2",
                            div { class: "stat-title text-xs", "Adjustment" }
                            div {
                                class: if p.delta_minor == 0 {
                                    "stat-value text-base font-mono"
                                } else if p.delta_minor > 0 {
                                    "stat-value text-base font-mono text-success"
                                } else {
                                    "stat-value text-base font-mono text-error"
                                },
                                "{format_money(p.delta_minor, &currency)}"
                            }
                        }
                    }
                }

                if !snapshots().is_empty() {
                    div { class: "mb-3",
                        div { class: "font-medium text-sm mb-1", "Past reconciliations" }
                        ul { class: "text-xs",
                            {snapshots().iter().map(|s| {
                                let s_id = s.id.clone();
                                let s_delete = (s.id.clone(), s.on_date.clone());
                                let drift = s.drift_minor;
                                let date = s.on_date.clone();
                                rsx! {
                                    li { key: "{s.id}", class: "flex items-center justify-between py-1 border-b border-base-200",
                                        span {
                                            "{date} → {format_money(s.actual_balance_minor, &currency)}"
                                            if drift != 0 {
                                                span { class: "badge badge-warning badge-xs ml-2",
                                                    "drift {format_money(drift, &currency)}"
                                                }
                                            }
                                        }
                                        span {
                                            if drift != 0 {
                                                button {
                                                    class: "btn btn-ghost btn-xs",
                                                    onclick: move |_| {
                                                        let id = s_id.clone();
                                                        spawn(async move {
                                                            match use_finance::recompute_snapshot(&id).await {
                                                                Ok(_) => snapshot_changed(),
                                                                Err(e) => error.set(Some(e)),
                                                            }
                                                        });
                                                    },
                                                    "Recompute"
                                                }
                                            }
                                            button {
                                                class: "btn btn-ghost btn-xs text-error",
                                                onclick: move |_| delete_target.set(Some(s_delete.clone())),
                                                "Delete"
                                            }
                                        }
                                    }
                                }
                            })}
                        }
                    }
                }

                div { class: "modal-action",
                    button { class: "btn btn-ghost", onclick: move |_| on_close.call(()), "Close" }
                    button {
                        class: "btn btn-outline",
                        disabled: busy(),
                        onclick: do_preview,
                        "Preview"
                    }
                    button {
                        class: "btn btn-primary",
                        disabled: busy() || preview().is_none(),
                        onclick: do_apply,
                        if busy() { "Applying…" } else { "Apply" }
                    }
                }
            }
        }
        if let Some((id, name)) = delete_target() {
            ConfirmDialog {
                title: "Delete reconciliation?",
                text: format!("The check of {name} and its adjustment will be deleted."),
                confirm: "Delete",
                on_confirm: move |_| {
                    let id = id.clone();
                    spawn(async move {
                        match use_finance::delete_snapshot(&id).await {
                            Ok(_) => snapshot_changed(),
                            Err(e) => error.set(Some(e)),
                        }
                    });
                },
                on_close: move |_| delete_target.set(None),
            }
        }
    }
}

const PATTERN_KINDS: [(&str, &str); 4] = [
    ("substring", "Contains"),
    ("starts_with", "Starts with"),
    ("wildcard", "Wildcard"),
    ("regex", "Regex"),
];

fn pattern_kind_label(value: &str) -> String {
    PATTERN_KINDS
        .iter()
        .find(|(id, _)| *id == value)
        .map_or(value, |(_, label)| label)
        .to_string()
}

#[component]
fn RulesTab() -> Element {
    let mut rules: Signal<Vec<FinanceRuleResponse>> = use_signal(Vec::new);
    let mut categories: Signal<Vec<FinanceCategoryResponse>> = use_signal(Vec::new);
    let mut delete_target: DeleteTarget = use_signal(|| None);
    let mut loading = use_signal(|| true);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut refresh = use_signal(|| 0u32);
    let mut show_create = use_signal(|| false);
    let mut edit_target: Signal<Option<FinanceRuleResponse>> = use_signal(|| None);
    let mut applying = use_signal(|| false);
    let mut apply_summary: Signal<Option<(u32, u32)>> = use_signal(|| None);
    let mut reordering = use_signal(|| false);
    let mut drag_rule_idx: Signal<Option<usize>> = use_signal(|| None);
    let mut drop_rule_idx: Signal<Option<usize>> = use_signal(|| None);
    use_drag_cleanup(move || {
        if drag_rule_idx.peek().is_some() {
            drag_rule_idx.set(None);
            drop_rule_idx.set(None);
        }
    });

    use_effect(move || {
        let _ = refresh();
        spawn(async move {
            loading.set(true);
            match use_finance::list_rules().await {
                Ok(list) => {
                    rules.set(list);
                    error.set(None);
                }
                Err(e) => error.set(Some(e)),
            }
            if let Ok(cats) = use_finance::list_categories().await {
                categories.set(cats);
            }
            loading.set(false);
        });
    });

    let run_apply = move |_| {
        if applying() {
            return;
        }
        applying.set(true);
        apply_summary.set(None);
        error.set(None);
        spawn(async move {
            match use_finance::apply_rules().await {
                Ok(s) => apply_summary.set(Some((s.updated, s.still_unmatched))),
                Err(e) => error.set(Some(e)),
            }
            applying.set(false);
        });
    };

    let mut finish_reorder = move || {
        let from = *drag_rule_idx.peek();
        let to = *drop_rule_idx.peek();
        drag_rule_idx.set(None);
        drop_rule_idx.set(None);
        let (Some(from), Some(to)) = (from, to) else {
            return;
        };
        if from == to || reordering() {
            return;
        }

        let previous = rules.peek().clone();
        if from >= previous.len() {
            return;
        }
        let mut next = previous.clone();
        let item = next.remove(from);
        let to_clamped = to.min(next.len());
        next.insert(to_clamped, item);
        for (idx, rule) in next.iter_mut().enumerate() {
            rule.priority = (idx as i32).saturating_mul(100);
        }
        let ordered_ids: Vec<String> = next.iter().map(|r| r.id.clone()).collect();
        rules.set(next);
        reordering.set(true);
        error.set(None);
        spawn(async move {
            if let Err(e) = use_finance::reorder_rules(&ordered_ids).await {
                rules.set(previous);
                error.set(Some(e));
            }
            reordering.set(false);
        });
    };

    rsx! {
        div { class: "flex flex-wrap justify-between items-center gap-2 mb-4",
            h2 { class: "text-xl font-semibold", "Categorization rules" }
            div { class: "flex gap-2",
                button {
                    class: "btn btn-ghost btn-sm",
                    disabled: applying() || rules().is_empty(),
                    onclick: run_apply,
                    if applying() { "Applying…" } else { "Apply to existing" }
                }
                button {
                    class: "btn btn-primary btn-sm",
                    onclick: move |_| show_create.set(true),
                    "New rule"
                }
            }
        }
        if let Some((updated, unmatched)) = apply_summary() {
            div { class: "alert alert-success mb-3",
                "Updated {updated} transaction(s). Still uncategorized: {unmatched}."
            }
        }
        if let Some(e) = error() {
            div { class: "alert alert-error mb-3", "{e}" }
        }
        if loading() && rules().is_empty() {
            div { class: "flex justify-center py-8",
                span { class: "loading loading-spinner loading-lg" }
            }
        } else if rules().is_empty() {
            div { class: "text-center py-10 opacity-60",
                p { "No rules yet." }
                p { class: "text-sm mt-2", "Rules auto-categorize transactions whose description matches a pattern. They apply during CSV import and via the \"Apply to existing\" button." }
            }
        } else {
            div { class: "overflow-x-auto",
                table { class: "table table-zebra",
                    thead { tr {
                        th { class: "w-10", "" }
                        th { "Name" }
                        th { class: "hidden sm:table-cell", "Pattern" }
                        th { class: "hidden md:table-cell", "Match" }
                        th { class: "hidden sm:table-cell", "Category" }
                        th { "" }
                    } }
                    tbody {
                        onpointerup: move |_| finish_reorder(),
                        onpointercancel: move |_| {
                            drag_rule_idx.set(None);
                            drop_rule_idx.set(None);
                        },
                        {rules().iter().enumerate().map(|(idx, r)| {
                            let r_edit = r.clone();
                            let r_delete = (r.id.clone(), r.name.clone());
                            let category_name = category_label(&categories(), &r.category_id).unwrap_or_else(|| "—".into());
                            let kind = pattern_kind_label(&r.pattern_kind);
                            let enabled = r.enabled;
                            let drag_source = *drag_rule_idx.read() == Some(idx);
                            let drag_from = *drag_rule_idx.read();
                            let drop_target = drag_rule_idx.read().is_some()
                                && *drop_rule_idx.read() == Some(idx)
                                && !drag_source;
                            let row_class = if drag_source {
                                "opacity-30"
                            } else if drop_target {
                                if drag_from.unwrap_or(0) > idx {
                                    "border-t-2 border-t-primary bg-primary/5"
                                } else {
                                    "border-b-2 border-b-primary bg-primary/5"
                                }
                            } else if enabled {
                                "hover:bg-base-200"
                            } else {
                                "opacity-50 hover:bg-base-200"
                            };
                            rsx! {
                                tr {
                                    key: "{r.id}",
                                    class: "{row_class} group transition-colors",
                                    onpointerenter: move |_| {
                                        if drag_rule_idx.peek().is_some() {
                                            drop_rule_idx.set(Some(idx));
                                        }
                                    },
                                    td {
                                        class: "w-10 px-1 cursor-grab active:cursor-grabbing",
                                        style: "touch-action: none;",
                                        onpointerdown: move |e: Event<PointerData>| {
                                            e.stop_propagation();
                                            e.prevent_default();
                                            release_pointer(&e);
                                            drag_rule_idx.set(Some(idx));
                                            drop_rule_idx.set(Some(idx));
                                        },
                                        span {
                                            class: "inline-flex",
                                            title: "Drag to reorder",
                                            IconGripVertical {
                                                class: "w-4 h-4 text-base-content/30 group-hover:text-base-content/60".to_string()
                                            }
                                        }
                                    }
                                    td {
                                        "{r.name}"
                                        if !enabled { span { class: "badge badge-ghost ml-2 text-xs", "disabled" } }
                                            div { class: "sm:hidden text-xs opacity-70", "{category_name}" }
                                    }
                                    td { class: "hidden sm:table-cell font-mono text-xs break-all", "{r.pattern}" }
                                    td { class: "hidden md:table-cell opacity-70 text-xs", "{kind}" }
                                    td { class: "hidden sm:table-cell", "{category_name}" }
                                    td { class: "text-right whitespace-nowrap",
                                        button {
                                            class: "btn btn-ghost btn-xs",
                                            onclick: move |_| edit_target.set(Some(r_edit.clone())),
                                            "Edit"
                                        }
                                        button {
                                            class: "btn btn-ghost btn-xs text-error",
                                            onclick: move |_| delete_target.set(Some(r_delete.clone())),
                                            "Delete"
                                        }
                                    }
                                }
                            }
                        })}
                    }
                }
            }
        }
        if let Some((id, name)) = delete_target() {
            ConfirmDialog {
                title: "Delete rule?",
                text: format!("\"{name}\" will be deleted. Transactions keep their categories until the rules are applied again."),
                confirm: "Delete",
                on_confirm: move |_| {
                    let id = id.clone();
                    spawn(async move {
                        match use_finance::delete_rule(&id).await {
                            Ok(_) => refresh += 1,
                            Err(e) => error.set(Some(e)),
                        }
                    });
                },
                on_close: move |_| delete_target.set(None),
            }
        }
        if show_create() {
            RuleFormModal {
                initial: None,
                categories: categories(),
                on_close: move |_| show_create.set(false),
                on_saved: move |_| { show_create.set(false); refresh += 1; },
            }
        }
        if let Some(r) = edit_target() {
            RuleFormModal {
                key: "{r.id}",
                initial: Some(r.clone()),
                categories: categories(),
                on_close: move |_| edit_target.set(None),
                on_saved: move |_| { edit_target.set(None); refresh += 1; },
            }
        }
    }
}

#[derive(Clone, PartialEq)]
pub struct RulePrefill {
    pub pattern: String,
    /// Preselected category. Without one the user has to choose.
    pub category_id: Option<String>,
    /// Used as a starting name (typically derived from the transaction
    /// description), but the user can change it before saving.
    pub name: String,
}

#[component]
fn RuleFormModal(
    initial: Option<FinanceRuleResponse>,
    #[props(default)] prefill: Option<RulePrefill>,
    categories: Vec<FinanceCategoryResponse>,
    on_close: EventHandler<()>,
    on_saved: EventHandler<()>,
) -> Element {
    let is_edit = initial.is_some();
    let editing_id = initial.as_ref().map(|r| r.id.clone());
    let mut priority = use_signal(|| initial.as_ref().map(|r| r.priority).unwrap_or(0));

    let mut name = use_signal(|| {
        initial
            .as_ref()
            .map(|r| r.name.clone())
            .or_else(|| prefill.as_ref().map(|p| p.name.clone()))
            .unwrap_or_default()
    });
    let mut pattern = use_signal(|| {
        initial
            .as_ref()
            .map(|r| r.pattern.clone())
            .or_else(|| prefill.as_ref().map(|p| p.pattern.clone()))
            .unwrap_or_default()
    });
    let mut pattern_kind = use_signal(|| {
        initial
            .as_ref()
            .map(|r| r.pattern_kind.clone())
            .unwrap_or_else(|| "substring".into())
    });
    let mut case_insensitive =
        use_signal(|| initial.as_ref().map(|r| r.case_insensitive).unwrap_or(true));
    let mut category_id = use_signal(|| {
        initial
            .as_ref()
            .map(|r| r.category_id.clone())
            .or_else(|| prefill.as_ref().and_then(|p| p.category_id.clone()))
            .unwrap_or_default()
    });
    let mut enabled = use_signal(|| initial.as_ref().map(|r| r.enabled).unwrap_or(true));

    let mut created_categories: Signal<Vec<FinanceCategoryResponse>> = use_signal(Vec::new);
    let mut show_new_cat = use_signal(|| false);
    let mut new_cat_name = use_signal(String::new);
    let mut new_cat_busy = use_signal(|| false);

    let mut test_results: Signal<Option<TestRuleResponse>> = use_signal(|| None);
    let mut submitting = use_signal(|| false);
    let mut changed = use_signal(|| false);
    let mut applying = use_signal(|| false);
    let mut apply_result: Signal<Option<(u32, u32)>> = use_signal(|| None);
    let mut error: Signal<Option<String>> = use_signal(|| None);

    let cat_options = category_options(&with_created(&categories, &created_categories()));
    // Set once a new rule is stored, so that a second attempt does not add it again.
    let mut saved_id: Signal<Option<String>> = use_signal(|| editing_id.clone());

    let run_test = move |_| {
        let req = TestRuleRequest {
            pattern: pattern(),
            pattern_kind: pattern_kind(),
            case_insensitive: case_insensitive(),
        };
        error.set(None);
        spawn(async move {
            let result = use_finance::test_rule(&req).await;
            let unchanged = *pattern.peek() == req.pattern
                && *pattern_kind.peek() == req.pattern_kind
                && *case_insensitive.peek() == req.case_insensitive;
            if !unchanged {
                return;
            }
            match result {
                Ok(r) => test_results.set(Some(r)),
                Err(e) => error.set(Some(e)),
            }
        });
    };

    let mut submit = move |apply: bool| {
        if submitting() || applying() {
            return;
        }
        if category_id().is_empty() {
            error.set(Some("Choose a category".into()));
            return;
        }
        let req = FinanceRuleRequest {
            name: name(),
            pattern: pattern(),
            pattern_kind: pattern_kind(),
            case_insensitive: case_insensitive(),
            category_id: category_id(),
            priority: priority(),
            enabled: enabled(),
        };
        submitting.set(true);
        error.set(None);
        spawn(async move {
            let existing = saved_id.peek().clone();
            let saved = match &existing {
                Some(id) => use_finance::update_rule(id, &req).await,
                None => use_finance::create_rule(&req).await,
            };
            submitting.set(false);
            match saved {
                Ok(rule) => {
                    saved_id.set(Some(rule.id));
                    priority.set(rule.priority);
                    changed.set(true);
                }
                Err(e) => {
                    error.set(Some(e));
                    return;
                }
            }
            if !apply {
                on_saved.call(());
                return;
            }
            applying.set(true);
            match use_finance::apply_rules().await {
                Ok(s) => apply_result.set(Some((s.updated, s.still_unmatched))),
                Err(e) => error.set(Some(format!("The rule is saved, but not applied: {e}"))),
            }
            applying.set(false);
        });
    };

    rsx! {
        div { class: "modal modal-open",
            div { class: "modal-box max-w-2xl",
                h3 { class: "font-bold text-lg mb-3",
                    if is_edit { "Edit rule" } else { "New rule" }
                }
                if let Some(e) = error() {
                    div { class: "alert alert-error mb-3", "{e}" }
                }
                div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
                    div { class: "form-control md:col-span-2",
                        label { class: "label", span { class: "label-text", "Name" } }
                        input {
                            class: "input input-bordered",
                            value: "{name}",
                            oninput: move |e| name.set(e.value()),
                        }
                    }
                    div { class: "form-control md:col-span-2",
                        label { class: "label",
                            span { class: "label-text", "Pattern" }
                        }
                        input {
                            class: "input input-bordered font-mono",
                            value: "{pattern}",
                            placeholder: "e.g. spotify, PayPal*Amazon*, ^Miete",
                            oninput: move |e| {
                                pattern.set(e.value());
                                test_results.set(None);
                            },
                        }
                    }
                    div { class: "form-control min-w-0",
                        span { class: "block text-sm pb-2", "Match" }
                        select {
                            class: "select select-bordered w-full",
                            onchange: move |e| {
                                pattern_kind.set(e.value());
                                test_results.set(None);
                            },
                            for (id, label) in PATTERN_KINDS {
                                option { key: "{id}", value: id, selected: pattern_kind() == id, {label} }
                            }
                        }
                    }
                    div { class: "form-control min-w-0",
                        span { class: "block text-sm pb-2", "Options" }
                        label { class: "flex min-h-12 items-center gap-3 rounded-lg border border-base-300 px-3 cursor-pointer",
                            input {
                                r#type: "checkbox",
                                class: "checkbox checkbox-sm",
                                checked: case_insensitive(),
                                oninput: move |e| {
                                    case_insensitive.set(e.checked());
                                    test_results.set(None);
                                },
                            }
                            span { class: "label-text", "Case-insensitive" }
                        }
                    }
                    div { class: "form-control md:col-span-2 min-w-0",
                        label { class: "label",
                            span { class: "label-text", "Category" }
                            if !show_new_cat() {
                                button {
                                    r#type: "button",
                                    class: "label-text-alt link link-primary",
                                    onclick: move |_| { new_cat_name.set(String::new()); show_new_cat.set(true); },
                                    "+ New"
                                }
                            }
                        }
                        if show_new_cat() {
                            div { class: "grid grid-cols-1 sm:grid-cols-[minmax(0,1fr)_auto_auto] gap-2",
                                input {
                                    class: "input input-bordered input-sm w-full min-w-0",
                                    placeholder: "Category name",
                                    value: "{new_cat_name}",
                                    oninput: move |e| new_cat_name.set(e.value()),
                                }
                                button {
                                    r#type: "button",
                                    class: "btn btn-sm",
                                    disabled: new_cat_busy() || new_cat_name().trim().is_empty(),
                                    onclick: move |_| {
                                        new_cat_busy.set(true);
                                        let name = new_cat_name().trim().to_string();
                                        spawn(async move {
                                            let req = CreateFinanceCategoryRequest {
                                                name,
                                                parent_id: None,
                                                colour: None,
                                            };
                                            match use_finance::create_category(&req).await {
                                                Ok(c) => {
                                                    category_id.set(c.id.clone());
                                                    created_categories.write().push(c);
                                                    show_new_cat.set(false);
                                                }
                                                Err(e) => error.set(Some(e)),
                                            }
                                            new_cat_busy.set(false);
                                        });
                                    },
                                    if new_cat_busy() { "…" } else { "Add" }
                                }
                                button {
                                    r#type: "button",
                                    class: "btn btn-ghost btn-sm",
                                    onclick: move |_| show_new_cat.set(false),
                                    "Cancel"
                                }
                            }
                        } else {
                            select {
                                class: "select select-bordered w-full",
                                onchange: move |e| category_id.set(e.value()),
                                option { value: "", disabled: true, selected: category_id().is_empty(), "Choose a category" }
                                {cat_options.into_iter().map(|(id, n)| rsx! {
                                    option {
                                        key: "{id}",
                                        value: "{id}",
                                        selected: category_id() == id,
                                        "{n}"
                                    }
                                })}
                            }
                        }
                    }
                    div { class: "form-control md:col-span-2 min-w-0",
                        span { class: "block text-sm pb-2", "Status" }
                        label { class: "flex min-h-12 items-center gap-3 rounded-lg border border-base-300 px-3 cursor-pointer",
                            input {
                                r#type: "checkbox",
                                class: "checkbox checkbox-sm",
                                checked: enabled(),
                                oninput: move |e| enabled.set(e.checked()),
                            }
                            span { class: "label-text", "Enabled" }
                        }
                    }
                }
                div { class: "divider my-2" }
                div { class: "flex items-center justify-between mb-2",
                    div { class: "font-medium text-sm", "Test against recent transactions" }
                    button {
                        class: "btn btn-ghost btn-sm",
                        onclick: run_test,
                        "Run test"
                    }
                }
                if let Some(r) = test_results() {
                    if r.matches.is_empty() {
                        div { class: "opacity-60 text-sm", "No matches in the last {r.sampled} transactions." }
                    } else {
                        div { class: "text-sm",
                            div { class: "mb-1 opacity-70", "{r.matches.len()} match(es) in the last {r.sampled}:" }
                            ul { class: "max-h-40 overflow-y-auto text-xs",
                                {r.matches.iter().map(|m: &TestRuleMatch| {
                                    let date = m.date.get(..10).unwrap_or(&m.date).to_string();
                                    rsx! {
                                        li { key: "{m.transaction_id}", class: "py-0.5",
                                            span { class: "opacity-60 mr-2", "{date}" }
                                            "{m.description}"
                                        }
                                    }
                                })}
                            }
                        }
                    }
                }

                if let Some((updated, unmatched)) = apply_result() {
                    div { class: "alert alert-success mb-2",
                        "Saved & applied. Updated {updated} transaction(s); still uncategorized: {unmatched}."
                    }
                }

                div { class: "modal-action",
                    button {
                        class: "btn btn-ghost",
                        onclick: move |_| {
                            if changed() {
                                on_saved.call(());
                            } else {
                                on_close.call(());
                            }
                        },
                        if changed() { "Close" } else { "Cancel" }
                    }
                    if apply_result().is_none() {
                        button {
                            class: "btn",
                            disabled: submitting() || applying(),
                            onclick: move |_| submit(true),
                            if applying() { "Applying…" } else { "Save & apply" }
                        }
                        button {
                            class: "btn btn-primary",
                            disabled: submitting() || applying(),
                            onclick: move |_| submit(false),
                            if submitting() { "Saving…" } else if is_edit { "Save" } else { "Create" }
                        }
                    }
                }
            }
        }
    }
}
