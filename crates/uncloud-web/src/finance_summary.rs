//! Category names and sums for the finance pages.

use std::collections::{BTreeMap, HashMap};

use uncloud_common::{CategorySummaryItem, FinanceCategoryResponse};

pub fn category_has_children(categories: &[FinanceCategoryResponse], category_id: &str) -> bool {
    categories
        .iter()
        .any(|c| c.parent_id.as_deref() == Some(category_id))
}

pub fn category_effective_roots(
    categories: &[FinanceCategoryResponse],
) -> Vec<FinanceCategoryResponse> {
    categories
        .iter()
        .filter(|c| {
            c.parent_id
                .as_ref()
                .map(|pid| !categories.iter().any(|parent| &parent.id == pid))
                .unwrap_or(true)
        })
        .cloned()
        .collect()
}

pub fn category_children(
    categories: &[FinanceCategoryResponse],
    parent_id: &str,
) -> Vec<FinanceCategoryResponse> {
    categories
        .iter()
        .filter(|c| c.parent_id.as_deref() == Some(parent_id))
        .cloned()
        .collect()
}

pub fn category_label(categories: &[FinanceCategoryResponse], category_id: &str) -> Option<String> {
    let category = categories.iter().find(|c| c.id == category_id)?;
    if let Some(parent_id) = category.parent_id.as_ref() {
        if let Some(parent) = categories.iter().find(|c| &c.id == parent_id) {
            return Some(format!("{} / {}", parent.name, category.name));
        }
    }
    Some(category.name.clone())
}

/// `(id, label)` for a select, subcategories right after their parent.
pub fn category_options(categories: &[FinanceCategoryResponse]) -> Vec<(String, String)> {
    let mut options: Vec<(String, String)> = categories
        .iter()
        .filter_map(|c| Some((c.id.clone(), category_label(categories, &c.id)?)))
        .collect();
    options.sort_by_key(|(_, label)| label.to_lowercase());
    options
}

#[derive(Clone, Debug, PartialEq)]
pub struct BreakdownChild {
    pub category_id: String,
    pub name: String,
    pub total: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BreakdownRow {
    pub category_id: Option<String>,
    pub name: String,
    /// Includes the children.
    pub total: i64,
    pub children: Vec<BreakdownChild>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CurrencySummary {
    pub currency: String,
    pub income: i64,
    pub expense: i64,
    pub rows: Vec<BreakdownRow>,
}

/// One summary per currency. `category` limits it to that category and its
/// children, or to entries without one for `Some(None)`.
pub fn summarize(
    items: &[CategorySummaryItem],
    categories: &[FinanceCategoryResponse],
    category: Option<Option<&str>>,
) -> Vec<CurrencySummary> {
    let mut by_currency: BTreeMap<&str, Vec<&CategorySummaryItem>> = BTreeMap::new();
    for item in items {
        let id = item.category_id.as_deref();
        let wanted = match category {
            None => true,
            Some(None) => id.is_none(),
            Some(Some(wanted)) => id.is_some_and(|id| {
                id == wanted
                    || categories
                        .iter()
                        .any(|c| c.id == id && c.parent_id.as_deref() == Some(wanted))
            }),
        };
        if wanted {
            by_currency.entry(&item.currency).or_default().push(item);
        }
    }
    by_currency
        .into_iter()
        .map(|(currency, items)| CurrencySummary {
            currency: currency.to_string(),
            income: items.iter().map(|item| item.income_minor).sum(),
            expense: items.iter().map(|item| item.expense_minor).sum(),
            rows: breakdown(&items, categories),
        })
        .collect()
}

fn breakdown(
    items: &[&CategorySummaryItem],
    categories: &[FinanceCategoryResponse],
) -> Vec<BreakdownRow> {
    let mut totals: HashMap<Option<String>, i64> = HashMap::new();
    for item in items {
        *totals.entry(item.category_id.clone()).or_default() +=
            item.income_minor + item.expense_minor;
    }

    let mut rows = Vec::new();
    for parent in category_effective_roots(categories) {
        let own = totals.remove(&Some(parent.id.clone()));
        let mut children: Vec<BreakdownChild> = category_children(categories, &parent.id)
            .into_iter()
            .filter_map(|child| {
                let total = totals.remove(&Some(child.id.clone()))?;
                Some(BreakdownChild {
                    category_id: child.id,
                    name: child.name,
                    total,
                })
            })
            .collect();
        children.sort_by_key(|child| -child.total.abs());
        if own.is_some() || !children.is_empty() {
            rows.push(BreakdownRow {
                category_id: Some(parent.id),
                name: parent.name,
                total: own.unwrap_or(0) + children.iter().map(|child| child.total).sum::<i64>(),
                children,
            });
        }
    }
    for (id, total) in totals {
        rows.push(BreakdownRow {
            name: match id {
                Some(_) => "Unknown category".into(),
                None => "Uncategorized".into(),
            },
            category_id: id,
            total,
            children: Vec::new(),
        });
    }
    rows.sort_by(|a, b| {
        b.total
            .abs()
            .cmp(&a.total.abs())
            .then_with(|| a.name.cmp(&b.name))
    });
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn category(id: &str, parent: Option<&str>) -> FinanceCategoryResponse {
        serde_json::from_value(serde_json::json!({
            "id": id, "parent_id": parent, "name": id.to_uppercase(), "colour": null,
            "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z",
        }))
        .unwrap()
    }

    fn item(
        category: Option<&str>,
        currency: &str,
        income: i64,
        expense: i64,
    ) -> CategorySummaryItem {
        serde_json::from_value(serde_json::json!({
            "category_id": category, "currency": currency,
            "income_minor": income, "expense_minor": expense, "count": 1,
        }))
        .unwrap()
    }

    #[test]
    fn currencies_are_never_added_up() {
        let categories = [category("home", None), category("rent", Some("home"))];
        let items = [
            item(Some("home"), "EUR", 0, -100),
            item(Some("rent"), "EUR", 0, -900),
            item(Some("rent"), "USD", 0, -50),
            item(None, "EUR", 3000, 0),
            item(Some("gone"), "EUR", 0, -1),
        ];
        let all = summarize(&items, &categories, None);
        assert_eq!(all.len(), 2);
        assert_eq!((all[0].income, all[0].expense), (3000, -1001));
        assert_eq!((all[1].income, all[1].expense), (0, -50));
        let rows: Vec<(&str, i64)> = all[0]
            .rows
            .iter()
            .map(|r| (r.name.as_str(), r.total))
            .collect();
        assert_eq!(
            rows,
            [
                ("Uncategorized", 3000),
                ("HOME", -1000),
                ("Unknown category", -1)
            ]
        );
        assert_eq!(all[0].rows[1].children[0].total, -900);
    }

    #[test]
    fn a_category_filter_includes_its_children() {
        let categories = [category("home", None), category("rent", Some("home"))];
        let items = [
            item(Some("home"), "EUR", 0, -100),
            item(Some("rent"), "EUR", 0, -900),
            item(None, "EUR", 0, -7),
        ];
        let expense = |filter| summarize(&items, &categories, filter)[0].expense;
        assert_eq!(expense(Some(Some("home"))), -1000);
        assert_eq!(expense(Some(Some("rent"))), -900);
        assert_eq!(expense(Some(None)), -7);
        assert_eq!(category_options(&categories)[1].1, "HOME / RENT");
    }
}
