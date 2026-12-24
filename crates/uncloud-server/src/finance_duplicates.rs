//! Finds finance transactions that probably record the same payment twice.
//!
//! The importer already skips rows it has seen. What is left are payments that
//! were entered by hand and imported later, and rows whose text the bank
//! changed between two exports.

use std::collections::{HashMap, HashSet};

use bson::oid::ObjectId;

use crate::models::{CategorySource, FinanceTransaction, MergedImport};

pub struct DuplicateGroup {
    /// Oldest entry first.
    pub transactions: Vec<FinanceTransaction>,
    /// Same date and text, with enough statement history to preselect.
    pub exact: bool,
}

fn normalized(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn days_between(a: &FinanceTransaction, b: &FinanceTransaction) -> i64 {
    (a.date.date_naive() - b.date.date_naive()).num_days().abs()
}

fn imports(t: &FinanceTransaction) -> impl Iterator<Item = (Option<ObjectId>, Option<&str>)> {
    // Equal rows of one file share a reference up to a counter, as in "ab12-2".
    let base = |reference: &'_ str| reference.split('-').next().unwrap_or_default().len();
    std::iter::once((t.import_run_id, t.source_ref.as_deref()))
        .chain(
            t.merged_imports
                .iter()
                .map(|m| (m.import_run_id, m.source_ref.as_deref())),
        )
        .map(move |(run, reference)| (run, reference.map(|r| &r[..base(r)])))
}

/// One statement lists every payment once, so two of its rows are two payments
/// however much they look alike.
fn from_one_statement(a: &FinanceTransaction, b: &FinanceTransaction) -> bool {
    // A corrected schema can read the same row differently. Separate rows
    // of the same file remain distinct even when each parse skipped the other.
    a.statement_rows.iter().any(|left| {
        b.statement_rows
            .iter()
            .any(|right| left.file_sha256 == right.file_sha256 && left.line != right.line)
    }) || imports(a).any(|(run_a, ref_a)| {
        imports(b).any(|(run_b, ref_b)| {
            (run_a.is_some() && run_a == run_b) || (ref_a.is_some() && ref_a == ref_b)
        })
    })
}

pub fn compatible(a: &FinanceTransaction, b: &FinanceTransaction, days: i64) -> bool {
    days_between(a, b) <= days && !from_one_statement(a, b)
}

/// Groups entries of the same account and amount that are at most `max_days`
/// apart. The best matches are paired first, so that two equal payments that
/// were each recorded twice form two groups.
pub fn find_duplicates(
    transactions: Vec<FinanceTransaction>,
    max_days: i64,
) -> Vec<DuplicateGroup> {
    let mut candidates: HashMap<(ObjectId, i64), Vec<FinanceTransaction>> = HashMap::new();
    for t in transactions {
        candidates
            .entry((t.account_id, t.amount_minor))
            .or_default()
            .push(t);
    }

    let mut groups = Vec::new();
    for mut rows in candidates.into_values() {
        rows.sort_by_key(|t| (t.date, t.id));
        let texts: Vec<String> = rows.iter().map(|t| normalized(&t.description)).collect();
        let mut pairs = Vec::new();
        for i in 0..rows.len() {
            for j in i + 1..rows.len() {
                let days = days_between(&rows[i], &rows[j]);
                if days > max_days {
                    break;
                }
                if !from_one_statement(&rows[i], &rows[j]) {
                    pairs.push((texts[i] != texts[j], days, i, j));
                }
            }
        }
        pairs.sort_unstable();

        let mut cluster_of: Vec<usize> = (0..rows.len()).collect();
        let mut clusters: Vec<Vec<usize>> = (0..rows.len()).map(|i| vec![i]).collect();
        for (_, _, i, j) in pairs {
            let (a, b) = (cluster_of[i], cluster_of[j]);
            let compatible = a != b
                && clusters[a].iter().all(|&x| {
                    clusters[b]
                        .iter()
                        .all(|&y| compatible(&rows[x], &rows[y], max_days))
                });
            if compatible {
                let moved = std::mem::take(&mut clusters[b]);
                for &row in &moved {
                    cluster_of[row] = a;
                }
                clusters[a].extend(moved);
            }
        }

        let mut rows: Vec<Option<FinanceTransaction>> = rows.into_iter().map(Some).collect();
        for cluster in clusters.into_iter().filter(|c| c.len() > 1) {
            let same_text = cluster.iter().all(|&i| texts[i] == texts[cluster[0]]);
            let mut transactions: Vec<_> = cluster.iter().filter_map(|&i| rows[i].take()).collect();
            let same_day = transactions
                .iter()
                .all(|t| days_between(t, &transactions[0]) == 0);
            // Older imports did not record skipped rows. Two imported entries
            // could have coexisted in a statement we no longer have.
            let mut imported = transactions.iter().filter(|t| {
                t.source_ref.is_some() || t.import_run_id.is_some() || !t.merged_imports.is_empty()
            });
            let incomplete_history =
                imported.clone().count() > 1 && imported.any(|t| t.statement_rows.is_empty());
            transactions.sort_by_key(|t| (t.created_at, t.id));
            groups.push(DuplicateGroup {
                transactions,
                exact: same_text && same_day && !incomplete_history,
            });
        }
    }
    groups.sort_by_key(|g| std::cmp::Reverse((g.transactions[0].date, g.transactions[0].id)));
    groups
}

/// Move what the user added to `removed`, and the memory of its import, to the
/// entry that stays.
pub fn merge_into(kept: &mut FinanceTransaction, removed: &FinanceTransaction) {
    if let ([kept_leg], [removed_leg]) = (kept.legs.as_mut_slice(), removed.legs.as_slice()) {
        let by_user = |source| matches!(source, CategorySource::User);
        if removed_leg.category_id.is_some()
            && (kept_leg.category_id.is_none()
                || (by_user(removed_leg.category_source) && !by_user(kept_leg.category_source)))
        {
            kept_leg.category_id = removed_leg.category_id;
            kept_leg.category_source = removed_leg.category_source;
            kept_leg.rule_id = removed_leg.rule_id;
        }
    }
    if let Some(notes) = removed.notes.as_deref() {
        kept.notes = Some(match kept.notes.take() {
            Some(own) if own.contains(notes) => own,
            Some(own) => format!("{own}\n{notes}"),
            None => notes.to_string(),
        });
    }
    for row in &removed.statement_rows {
        if !kept.statement_rows.contains(row) {
            kept.statement_rows.push(row.clone());
        }
    }
    for tag in &removed.tags {
        if !kept.tags.contains(tag) {
            kept.tags.push(tag.clone());
        }
    }
    if kept.raw_bank_category.is_none() {
        kept.raw_bank_category = removed.raw_bank_category.clone();
    }
    let by_hand = entered_by_hand(kept) || entered_by_hand(removed);
    kept.merged_imports.extend(own_import(removed));
    kept.merged_imports
        .extend(removed.merged_imports.iter().cloned());
    if by_hand {
        // Reverting the import must not take away what the user entered.
        kept.merged_imports.extend(own_import(kept));
        kept.source_ref = None;
        kept.source_date = None;
        kept.source_amount_minor = None;
        kept.import_run_id = None;
    }
}

fn entered_by_hand(t: &FinanceTransaction) -> bool {
    t.source_ref.is_none() && t.import_run_id.is_none()
}

fn own_import(t: &FinanceTransaction) -> Option<MergedImport> {
    (!entered_by_hand(t)).then(|| MergedImport {
        source_ref: t.source_ref.clone(),
        date: Some(t.source_date.unwrap_or(t.date.date_naive())),
        amount_minor: Some(t.source_amount_minor.unwrap_or(t.amount_minor)),
        import_run_id: t.import_run_id,
    })
}

/// Passes an entry of a reverted import on to another import that lists it or
/// that it was merged with; returns whether there is one. The previous import
/// stays known, for the same-statement check and so that importing the file
/// again skips the row.
pub fn hand_over(t: &mut FinanceTransaction, applied: &HashSet<ObjectId>) -> bool {
    let active = |run: Option<ObjectId>| run.is_some_and(|run| applied.contains(&run));
    let next = if let Some(at) = t
        .merged_imports
        .iter()
        .position(|import| active(import.import_run_id))
    {
        t.merged_imports.remove(at)
    } else if let Some(row) = t
        .statement_rows
        .iter()
        .find(|row| active(row.import_run_id))
    {
        MergedImport {
            source_ref: row
                .payment
                .as_ref()
                .map(|p| p.source_ref.clone())
                .or_else(|| t.source_ref.clone()),
            date: row.payment.as_ref().map(|p| p.date).or(t.source_date),
            amount_minor: row
                .payment
                .as_ref()
                .map(|p| p.amount_minor)
                .or(t.source_amount_minor),
            import_run_id: row.import_run_id,
        }
    } else {
        return false;
    };
    t.merged_imports.extend(own_import(t));
    t.source_ref = next.source_ref;
    t.source_date = next.date;
    t.source_amount_minor = next.amount_minor;
    t.import_run_id = next.import_run_id;
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{StatementRow, TransactionLeg};
    use chrono::{TimeZone, Utc};

    struct Book {
        account: ObjectId,
        rows: Vec<FinanceTransaction>,
    }

    impl Book {
        fn new() -> Self {
            Self {
                account: ObjectId::new(),
                rows: Vec::new(),
            }
        }

        fn add(&mut self, day: u32, text: &str, import: Option<(ObjectId, &str)>) -> ObjectId {
            let id = ObjectId::new();
            self.rows.push(FinanceTransaction {
                id,
                owner_id: self.account,
                account_id: self.account,
                currency: "EUR".into(),
                amount_minor: -500,
                description: text.into(),
                date: Utc.with_ymd_and_hms(2026, 5, day, 0, 0, 0).unwrap(),
                source_ref: import.map(|(_, reference)| reference.into()),
                raw_bank_category: None,
                notes: None,
                tags: vec![],
                legs: vec![TransactionLeg {
                    amount_minor: -500,
                    category_id: None,
                    category_source: CategorySource::Unset,
                    rule_id: None,
                    note: None,
                }],
                import_run_id: import.map(|(run, _)| run),
                source_snapshot_id: None,
                source_date: None,
                source_amount_minor: None,
                merged_imports: vec![],
                statement_rows: import
                    .map(|(run, _)| StatementRow {
                        payment: None,
                        file_sha256: run.to_hex(),
                        line: self.rows.len() as u32,
                        import_run_id: Some(run),
                    })
                    .into_iter()
                    .collect(),
                created_at: Utc.timestamp_opt(self.rows.len() as i64, 0).unwrap(),
                updated_at: Utc::now(),
            });
            id
        }

        fn found(&self, days: i64) -> Vec<Vec<ObjectId>> {
            let mut groups: Vec<Vec<ObjectId>> = find_duplicates(self.rows.clone(), days)
                .iter()
                .map(|g| g.transactions.iter().map(|t| t.id).collect())
                .collect();
            groups.sort();
            groups
        }
    }

    #[test]
    fn a_manual_entry_matches_its_imported_row() {
        let mut book = Book::new();
        let run = ObjectId::new();
        let manual = book.add(3, "Lunch", None);
        let imported = book.add(3, "CARD 123 CANTEEN", Some((run, "aa")));
        book.add(4, "Lunch", None);
        assert_eq!(book.found(0), [[manual, imported]]);
        assert!(!find_duplicates(book.rows.clone(), 0)[0].exact);
        assert!(book.found(0).len() == 1);
    }

    #[test]
    fn rows_of_one_statement_are_separate_payments() {
        let mut book = Book::new();
        let run = ObjectId::new();
        book.add(3, "Ticket", Some((run, "aa")));
        book.add(3, "Ticket", Some((run, "aa-2")));
        // A later export with a longer period only adds the third one.
        book.add(3, "Ticket", Some((ObjectId::new(), "aa-3")));
        assert!(book.found(3).is_empty());
    }

    #[test]
    fn legacy_imports_with_unknown_overlap_require_manual_review() {
        let mut book = Book::new();
        book.add(3, "Ticket", Some((ObjectId::new(), "aa")));
        book.add(3, "Ticket", Some((ObjectId::new(), "bb")));
        book.rows[0].statement_rows.clear();
        let groups = find_duplicates(book.rows, 0);
        assert_eq!(groups.len(), 1);
        assert!(!groups[0].exact);
    }

    #[test]
    fn equal_payments_that_were_recorded_twice_form_pairs() {
        let mut book = Book::new();
        let (first, second) = (ObjectId::new(), ObjectId::new());
        let a1 = book.add(3, "Ticket", Some((first, "aa")));
        let b1 = book.add(3, "Bus", Some((first, "bb")));
        let b2 = book.add(3, " bus ", Some((second, "cc")));
        let a2 = book.add(3, "TICKET", Some((second, "dd")));
        assert_eq!(book.found(0), [[a1, a2], [b1, b2]]);
        assert!(
            find_duplicates(book.rows.clone(), 0)
                .iter()
                .all(|g| g.exact)
        );
    }

    #[test]
    fn a_group_never_spans_more_than_the_allowed_days() {
        let mut book = Book::new();
        for day in [1, 3, 5, 7] {
            book.add(day, "Coffee", None);
        }
        assert!(book.found(0).is_empty());
        assert_eq!(book.found(2).len(), 2);
    }

    #[test]
    fn merging_keeps_what_the_user_added_and_remembers_the_import() {
        let mut book = Book::new();
        let run = ObjectId::new();
        book.add(3, "Lunch", None);
        book.add(3, "Canteen", Some((run, "aa")));
        book.add(3, "Other canteen", Some((run, "bb")));
        let category = ObjectId::new();
        book.rows[0].notes = Some("with Ann".into());
        book.rows[1].notes = Some("receipt filed".into());
        book.rows[1].legs[0].category_id = Some(category);
        book.rows[1].legs[0].category_source = CategorySource::User;

        let removed = book.rows.remove(1);
        merge_into(&mut book.rows[0], &removed);
        let kept = &book.rows[0];
        assert_eq!(kept.legs[0].category_id, Some(category));
        assert_eq!(kept.notes.as_deref(), Some("with Ann\nreceipt filed"));
        assert_eq!(kept.merged_imports[0].source_ref.as_deref(), Some("aa"));
        // The kept entry now stands for a row of the same statement.
        assert!(book.found(0).is_empty());
    }

    #[test]
    fn a_hand_entered_payment_does_not_belong_to_the_import_it_was_merged_into() {
        let mut book = Book::new();
        let run = ObjectId::new();
        book.add(3, "Canteen", Some((run, "aa")));
        book.add(3, "Lunch", None);
        let removed = book.rows.remove(1);
        let kept = &mut book.rows[0];
        merge_into(kept, &removed);
        assert_eq!(
            (kept.import_run_id, kept.source_ref.as_deref()),
            (None, None)
        );
        assert_eq!(kept.merged_imports.len(), 1);
        assert_eq!(kept.merged_imports[0].source_ref.as_deref(), Some("aa"));
    }

    #[test]
    fn an_entry_goes_once_all_of_its_imports_are_reverted() {
        let mut book = Book::new();
        let (first, second) = (ObjectId::new(), ObjectId::new());
        book.add(3, "Canteen", Some((first, "aa")));
        book.add(3, "Canteen", Some((second, "bb")));
        let removed = book.rows.remove(1);
        let kept = &mut book.rows[0];
        merge_into(kept, &removed);
        assert!(hand_over(kept, &HashSet::from([second])));
        assert_eq!(kept.import_run_id, Some(second));
        assert_eq!(kept.source_ref.as_deref(), Some("bb"));
        assert_eq!(kept.merged_imports[0].source_ref.as_deref(), Some("aa"));
        assert_eq!(kept.merged_imports[0].import_run_id, Some(first));
        assert!(!hand_over(kept, &HashSet::new()));
    }

    #[test]
    fn an_entry_passes_to_another_import_that_lists_it() {
        let mut book = Book::new();
        let (first, second) = (ObjectId::new(), ObjectId::new());
        book.add(3, "Canteen", Some((first, "aa")));
        let entry = &mut book.rows[0];
        entry.statement_rows.push(StatementRow {
            payment: None,
            file_sha256: "later".into(),
            line: 7,
            import_run_id: Some(second),
        });
        assert!(!hand_over(&mut entry.clone(), &HashSet::new()));
        assert!(hand_over(entry, &HashSet::from([second])));
        assert_eq!(entry.import_run_id, Some(second));
        assert_eq!(entry.source_ref.as_deref(), Some("aa"));
        assert_eq!(entry.merged_imports[0].import_run_id, Some(first));
    }
}
