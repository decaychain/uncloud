use std::collections::HashMap;

use dioxus::prelude::*;
use uncloud_common::{
    CreateMailAccountRequest, CreateMailIdentityRequest, FolderResponse, MailAccountResponse,
    MailAccountSyncResponse, MailAddressDto, MailAttachmentResponse, MailComposeMode,
    MailDraftResponse, MailFolderResponse, MailFolderRole, MailFolderRoleSource,
    MailIdentityResponse, MailMessageDetailResponse, MailMessageMutationAction,
    MailMessageSummaryResponse, MailProviderDiagnosticsResponse, MailProviderRoleStatus,
    MailSecurity, MailSentCopyDiagnosticStatus, MailServerSettings, UpdateMailAccountRequest,
    UpdateMailFolderRequest, UpdateMailIdentityRequest,
};
use wasm_bindgen::JsCast;

use crate::components::confirm_dialog::ConfirmDialog;
use crate::components::icons::{
    IconArchive, IconCheck, IconChevronRight, IconDownload, IconEye, IconFileText, IconFolder,
    IconFolderOpen, IconForward, IconMail, IconMoreVertical, IconMoveRight, IconPaperclip,
    IconPencil, IconPlus, IconRefreshCw, IconReply, IconReplyAll, IconSend, IconSettings, IconStar,
    IconTrash, IconX,
};
use crate::components::mail_compose::{ComposeStart, ComposeWindow};
use crate::components::scroll_sentinel::ScrollSentinel;
use crate::hooks::{api, use_files, use_mail};
use crate::local_time;
use crate::mail_text::{
    address_line, default_identity_id, forward_quote_html, forward_subject, identity_label,
    merge_first_page, message_recipients, message_sender, message_subject, non_empty,
    own_addresses, parse_port, reply_all_recipients, reply_quote_html, reply_recipients,
    reply_references, reply_subject, ComposeForm,
};
use crate::router::Route;
use crate::state::MailAccountDirtyTick;

const MAIL_MESSAGE_PAGE_SIZE: u32 = 50;
const MAIL_BACKFILL_PAGE_SIZE: u32 = 50;
const MAIL_STATUS_POLL_MS: u32 = 15_000;
const MAIL_NOTICE_TOAST_TIMEOUT_MS: u32 = 6_000;
const MAIL_MIN_SYNC_INTERVAL_MINUTES: u64 = 1;
const MAIL_MAX_SYNC_INTERVAL_MINUTES: u64 = 7 * 24 * 60;

#[derive(Clone, Copy, PartialEq, Eq)]
enum MailMobilePane {
    Folders,
    Messages,
    Detail,
}

/// What the page shows. Server answers can arrive after the user has moved on
/// to another account, folder or message, so everything here checks what is
/// selected before it changes what is shown.
#[derive(Clone, Copy)]
struct MailView {
    accounts: Signal<Vec<MailAccountResponse>>,
    folders: Signal<Vec<MailFolderResponse>>,
    drafts: Signal<Vec<MailDraftResponse>>,
    messages: Signal<Vec<MailMessageSummaryResponse>>,
    next_cursor: Signal<Option<String>>,
    has_more: Signal<bool>,
    detail: Signal<Option<MailMessageDetailResponse>>,
    loading_detail: Signal<bool>,
    account: Signal<String>,
    folder: Signal<String>,
    message: Signal<String>,
    selecting: Signal<bool>,
    selected_ids: Signal<Vec<String>>,
    move_target: Signal<String>,
    pane: Signal<MailMobilePane>,
    error: Signal<Option<String>>,
    notice: Signal<Option<String>>,
}

impl MailView {
    fn is_account(&self, account_id: &str) -> bool {
        self.account.peek().as_str() == account_id
    }

    fn is_folder(&self, account_id: &str, folder_id: &str) -> bool {
        self.is_account(account_id) && self.folder.peek().as_str() == folder_id
    }

    fn is_syncing(&self) -> bool {
        self.accounts
            .peek()
            .iter()
            .any(|account| self.is_account(&account.id) && account.sync_in_progress)
            || self.folders.peek().iter().any(|f| f.sync_in_progress)
    }

    fn select_account(mut self, account_id: &str) {
        self.account.set(account_id.to_string());
        self.select_folder("");
        self.folders.set(Vec::new());
        self.drafts.set(Vec::new());
        self.pane.set(MailMobilePane::Folders);
    }

    fn select_folder(mut self, folder_id: &str) {
        self.folder.set(folder_id.to_string());
        self.selecting.set(false);
        self.selected_ids.set(Vec::new());
        self.messages.set(Vec::new());
        self.next_cursor.set(None);
        self.has_more.set(false);
        self.close_message();
    }

    fn close_message(mut self) {
        self.message.set(String::new());
        self.move_target.set(String::new());
        self.detail.set(None);
        self.loading_detail.set(false);
        if *self.pane.peek() == MailMobilePane::Detail {
            self.pane.set(MailMobilePane::Messages);
        }
    }

    async fn load_account(mut self, account_id: &str) {
        self.reload_folders(account_id).await;
        match use_mail::list_drafts(account_id).await {
            Ok(rows) if self.is_account(account_id) => self.drafts.set(rows),
            Ok(_) => {}
            Err(e) => self.error.set(Some(e)),
        }
    }

    async fn reload_folders(mut self, account_id: &str) {
        match use_mail::list_folders(account_id).await {
            Ok(rows) if self.is_account(account_id) => self.folders.set(rows),
            Ok(_) => {}
            Err(e) => self.error.set(Some(e)),
        }
    }

    /// Loads the newest messages again and keeps older pages in place.
    async fn refresh_messages(mut self, account_id: &str, folder_id: &str) {
        let page =
            use_mail::list_messages(account_id, folder_id, MAIL_MESSAGE_PAGE_SIZE, None).await;
        if !self.is_folder(account_id, folder_id) {
            return;
        }
        let page = match page {
            Ok(page) => page,
            Err(e) => return self.error.set(Some(e)),
        };
        let current = self.messages.peek().clone();
        let (rows, keep_cursor) = merge_first_page(current, page.messages, page.has_more);
        self.messages.set(rows);
        if !keep_cursor {
            self.next_cursor.set(page.next_cursor);
            self.has_more.set(page.has_more);
        }
        self.drop_missing();
    }

    async fn load_older(mut self, account_id: &str, folder_id: &str, cursor: Option<&str>) {
        let page =
            use_mail::list_messages(account_id, folder_id, MAIL_MESSAGE_PAGE_SIZE, cursor).await;
        if !self.is_folder(account_id, folder_id) {
            return;
        }
        match page {
            Ok(page) => {
                let mut rows = self.messages.peek().clone();
                for message in page.messages {
                    match rows.iter_mut().find(|row| row.id == message.id) {
                        Some(row) => *row = message,
                        None => rows.push(message),
                    }
                }
                self.messages.set(rows);
                self.next_cursor.set(page.next_cursor);
                self.has_more.set(page.has_more);
            }
            Err(e) => self.error.set(Some(e)),
        }
    }

    async fn open_message(mut self, message_id: String) {
        self.message.set(message_id.clone());
        self.move_target.set(String::new());
        self.detail.set(None);
        self.loading_detail.set(true);
        self.error.set(None);
        self.pane.set(MailMobilePane::Detail);
        let result = use_mail::get_message(&message_id).await;
        if self.message.peek().as_str() != message_id {
            return;
        }
        match result {
            Ok(row) => {
                self.update_messages(std::slice::from_ref(&row.message));
                self.detail.set(Some(row));
            }
            Err(e) => self.error.set(Some(e)),
        }
        self.loading_detail.set(false);
    }

    fn update_messages(mut self, updated: &[MailMessageSummaryResponse]) {
        let updated: HashMap<&str, &MailMessageSummaryResponse> =
            updated.iter().map(|row| (row.id.as_str(), row)).collect();
        for row in self.messages.write().iter_mut() {
            if let Some(new) = updated.get(row.id.as_str()) {
                *row = (*new).clone();
            }
        }
        if let Some(detail) = self.detail.write().as_mut() {
            if let Some(new) = updated.get(detail.message.id.as_str()) {
                detail.message = (*new).clone();
            }
        }
    }

    fn remove_messages(mut self, removed: &[String]) {
        self.messages
            .write()
            .retain(|row| !removed.contains(&row.id));
        self.drop_missing();
    }

    /// Lets go of a selection or an open message that left the list.
    fn drop_missing(mut self) {
        let is_listed = |id: &String| self.messages.peek().iter().any(|row| &row.id == id);
        let kept: Vec<String> = self
            .selected_ids
            .peek()
            .iter()
            .filter(|id| is_listed(id))
            .cloned()
            .collect();
        self.selected_ids.set(kept);
        let open = self.message.peek().clone();
        if !open.is_empty() && !is_listed(&open) {
            self.close_message();
        }
    }

    fn mark_all_read(mut self) {
        let read: Vec<_> = self
            .messages
            .peek()
            .iter()
            .chain(self.detail.peek().iter().map(|detail| &detail.message))
            .cloned()
            .map(mark_message_read)
            .collect();
        self.update_messages(&read);
        self.error.set(None);
    }

    /// Reads, stars, moves or removes one message.
    async fn mutate(
        mut self,
        message: MailMessageSummaryResponse,
        action: MailMessageMutationAction,
        target: Option<String>,
    ) {
        self.error.set(None);
        self.notice.set(None);
        match use_mail::mutate_message(&message.id, action, target).await {
            Ok(result) => {
                if let Some(updated) = result.message {
                    self.update_messages(&[updated]);
                }
                if result.removed_from_folder {
                    self.remove_messages(std::slice::from_ref(&message.id));
                    let label = match result.destination_folder_path {
                        Some(path) if action == MailMessageMutationAction::Move => {
                            format!("Message moved to {path}")
                        }
                        _ => bulk_action_success_label(action, 1),
                    };
                    self.notice.set(Some(label));
                }
                self.reload_folders(&message.account_id).await;
            }
            Err(e) => self.error.set(Some(e)),
        }
    }

    async fn mutate_selected(mut self, action: MailMessageMutationAction) {
        let account_id = self.account.peek().clone();
        let ids = self.selected_ids.peek().clone();
        self.error.set(None);
        self.notice.set(None);
        match use_mail::bulk_mutate_messages(ids, action, None).await {
            Ok(result) => {
                self.update_messages(&result.messages);
                self.remove_messages(&result.removed_message_ids);
                if result.failed > 0 {
                    let count = result.failed;
                    let noun = if count == 1 { "message" } else { "messages" };
                    self.error
                        .set(Some(format!("{count} {noun} could not be changed.")));
                } else {
                    self.notice
                        .set(Some(bulk_action_success_label(action, result.succeeded)));
                }
                self.reload_folders(&account_id).await;
            }
            Err(e) => self.error.set(Some(e)),
        }
    }
}

#[component]
pub fn MailPage(#[props(default)] route_account_id: Option<String>) -> Element {
    let nav = use_navigator();
    let mut account_dirty = use_context::<Signal<MailAccountDirtyTick>>();
    let mut accounts = use_signal(Vec::<MailAccountResponse>::new);
    let mut identities = use_signal(Vec::<MailIdentityResponse>::new);
    let mut folders = use_signal(Vec::<MailFolderResponse>::new);
    let mut drafts = use_signal(Vec::<MailDraftResponse>::new);
    let messages = use_signal(Vec::<MailMessageSummaryResponse>::new);
    let detail = use_signal(|| None::<MailMessageDetailResponse>);
    let remote_images_loaded_messages = use_signal(Vec::<String>::new);
    let selected_account = use_signal(String::new);
    let selected_folder = use_signal(String::new);
    let selected_message = use_signal(String::new);
    let mut selecting_messages = use_signal(|| false);
    let mut selected_message_ids = use_signal(Vec::<String>::new);
    let mut mobile_mail_pane = use_signal(|| MailMobilePane::Folders);
    let mut loading = use_signal(|| true);
    let mut syncing = use_signal(|| false);
    let mut refreshing_folders = use_signal(|| false);
    let mut loading_more_messages = use_signal(|| false);
    let mut backfilling_messages = use_signal(|| false);
    let loading_detail = use_signal(|| false);
    let mut mutating_message = use_signal(|| false);
    let mut bulk_mutating_messages = use_signal(|| false);
    let mut move_target_folder = use_signal(String::new);
    let mut error = use_signal(|| None::<String>);
    let mut notice = use_signal(|| None::<String>);
    let mut notice_auto_dismiss_token = use_signal(|| 0u64);
    let mut sync_status = use_signal(|| None::<String>);
    let mut show_setup = use_signal(|| false);
    let mut compose = use_signal(|| None::<ComposeStart>);
    let mut compose_session = use_signal(|| 0u64);
    let open_draft_id = use_signal(|| None::<String>);
    let mut deleting_draft = use_signal(|| None::<MailDraftResponse>);
    let mut deleting_identity = use_signal(|| None::<MailIdentityResponse>);
    let mut settings_folder = use_signal(|| None::<MailFolderResponse>);
    let mut folder_role_value = use_signal(|| "auto".to_string());
    let mut folder_sync_enabled = use_signal(|| true);
    let mut saving_folder_settings = use_signal(|| false);
    let mut account_settings = use_signal(|| None::<MailAccountResponse>);
    let mut account_display_name = use_signal(String::new);
    let mut account_email_address = use_signal(String::new);
    let mut account_imap_host = use_signal(String::new);
    let mut account_imap_port = use_signal(String::new);
    let mut account_imap_security = use_signal(|| "tls".to_string());
    let mut account_imap_username = use_signal(String::new);
    let mut account_smtp_host = use_signal(String::new);
    let mut account_smtp_port = use_signal(String::new);
    let mut account_smtp_security = use_signal(|| "tls".to_string());
    let mut account_smtp_username = use_signal(String::new);
    let mut account_password = use_signal(String::new);
    let mut account_sync_enabled = use_signal(|| false);
    let mut account_sync_interval_minutes = use_signal(String::new);
    let mut account_sort_order = use_signal(String::new);
    let mut saving_account_settings = use_signal(|| false);
    let mut confirming_account_delete = use_signal(|| false);
    let mut deleting_account = use_signal(|| false);
    let mut provider_diagnostics = use_signal(|| None::<MailProviderDiagnosticsResponse>);
    let mut loading_provider_diagnostics = use_signal(|| false);
    let mut identity_editor_open = use_signal(|| false);
    let mut identity_editing_id = use_signal(String::new);
    let mut identity_display_name = use_signal(String::new);
    let mut identity_email_address = use_signal(String::new);
    let mut identity_reply_to = use_signal(String::new);
    let mut identity_signature = use_signal(String::new);
    let mut identity_is_default = use_signal(|| false);
    let mut saving_identity = use_signal(|| false);
    let mut deleting_identity_id = use_signal(String::new);
    let mut saving_attachment = use_signal(|| None::<MailAttachmentResponse>);
    let mut attachment_save_parent = use_signal(|| None::<String>);
    let mut attachment_save_folders = use_signal(Vec::<FolderResponse>::new);
    let mut attachment_save_breadcrumb = use_signal(Vec::<FolderResponse>::new);
    let mut attachment_save_loading = use_signal(|| false);
    let mut attachment_save_busy = use_signal(|| false);

    let mut display_name = use_signal(String::new);
    let mut email_address = use_signal(String::new);
    let mut imap_host = use_signal(String::new);
    let mut imap_port = use_signal(|| "993".to_string());
    let mut imap_security = use_signal(|| "tls".to_string());
    let mut imap_username = use_signal(String::new);
    let mut smtp_host = use_signal(String::new);
    let mut smtp_port = use_signal(|| "465".to_string());
    let mut smtp_security = use_signal(|| "tls".to_string());
    let mut smtp_username = use_signal(String::new);
    let mut password = use_signal(String::new);
    let mut creating = use_signal(|| false);

    let message_next_cursor = use_signal(|| None::<String>);
    let message_has_more = use_signal(|| false);
    let view = MailView {
        accounts,
        folders,
        drafts,
        messages,
        next_cursor: message_next_cursor,
        has_more: message_has_more,
        detail,
        loading_detail,
        account: selected_account,
        folder: selected_folder,
        message: selected_message,
        selecting: selecting_messages,
        selected_ids: selected_message_ids,
        move_target: move_target_folder,
        pane: mobile_mail_pane,
        error,
        notice,
    };

    let mut reset_setup = move || {
        for mut field in [
            display_name,
            email_address,
            imap_host,
            imap_username,
            smtp_host,
            smtp_username,
            password,
        ] {
            field.set(String::new());
        }
        imap_port.set("993".to_string());
        smtp_port.set("465".to_string());
        imap_security.set("tls".to_string());
        smtp_security.set("tls".to_string());
    };

    let mut open_compose = move |form: ComposeForm,
                                 draft: Option<MailDraftResponse>,
                                 quote_html: Option<String>,
                                 copy_attachments: bool| {
        let account_id = selected_account.peek().clone();
        let account_label = accounts
            .peek()
            .iter()
            .find(|account| account.id == account_id)
            .map(|account| format!("{} <{}>", account.display_name, account.email_address))
            .unwrap_or_default();
        let session = *compose_session.peek() + 1;
        compose_session.set(session);
        compose.set(Some(ComposeStart {
            session,
            account_id,
            account_label,
            form,
            draft,
            quote_html,
            copy_attachments,
        }));
        mobile_mail_pane.set(MailMobilePane::Detail);
    };
    let mut close_compose = move || {
        compose.set(None);
        if selected_message.peek().is_empty() {
            mobile_mail_pane.set(if selected_folder.peek().is_empty() {
                MailMobilePane::Folders
            } else {
                MailMobilePane::Messages
            });
        }
    };

    use_effect(move || {
        let Some(message) = notice() else {
            return;
        };
        let token = *notice_auto_dismiss_token.peek() + 1;
        notice_auto_dismiss_token.set(token);
        spawn(async move {
            gloo_timers::future::TimeoutFuture::new(MAIL_NOTICE_TOAST_TIMEOUT_MS).await;
            if *notice_auto_dismiss_token.peek() == token && *notice.peek() == Some(message) {
                notice.set(None);
            }
        });
    });

    use_effect(use_reactive!(|(route_account_id)| {
        let requested_account_id = route_account_id.clone().unwrap_or_default();
        spawn(async move {
            // The route param is the source of truth for the active account. Skip
            // reloading when this run is merely the echo of our own nav.replace
            // (the account is already selected and its data is loaded).
            if !requested_account_id.is_empty()
                && view.is_account(&requested_account_id)
                && !accounts.peek().is_empty()
            {
                return;
            }
            let session_before = *compose_session.peek();
            loading.set(accounts.peek().is_empty());
            match use_mail::list_accounts().await {
                Ok(list) => {
                    let selected = list
                        .iter()
                        .find(|account| account.id == requested_account_id)
                        .or(list.first())
                        .map(|account| account.id.clone())
                        .unwrap_or_default();
                    accounts.set(list);
                    if !view.is_account(&selected) {
                        if *compose_session.peek() == session_before {
                            compose.set(None);
                        }
                        view.select_account(&selected);
                    }
                    if requested_account_id != selected {
                        if selected.is_empty() {
                            nav.replace(Route::Mail {});
                        } else {
                            nav.replace(Route::MailAccount {
                                account_id: selected.clone(),
                            });
                        }
                    }
                    match use_mail::list_identities().await {
                        Ok(rows) => identities.set(rows),
                        Err(e) => error.set(Some(e)),
                    }
                    if !selected.is_empty() {
                        view.load_account(&selected).await;
                    }
                }
                Err(e) => error.set(Some(e)),
            }
            loading.set(false);
        });
    }));

    // Something about the accounts changed: another device, a finished sync,
    // or a draft that was saved after its window was gone.
    use_effect(move || {
        let _ = account_dirty().0;
        let account_id = selected_account.peek().clone();
        if account_id.is_empty() {
            return;
        }
        spawn(async move {
            if let Ok(rows) = use_mail::list_accounts().await {
                accounts.set(rows);
            }
            view.load_account(&account_id).await;
            let folder_id = selected_folder.peek().clone();
            if !folder_id.is_empty() && view.is_account(&account_id) {
                view.refresh_messages(&account_id, &folder_id).await;
            }
        });
    });

    use_effect(move || {
        if saving_attachment().is_none() {
            return;
        }
        let parent = attachment_save_parent();
        spawn(async move {
            attachment_save_loading.set(true);
            let rows = use_files::list_folders(parent.as_deref()).await;
            let breadcrumb = match &parent {
                Some(parent_id) => use_files::get_breadcrumb(parent_id).await,
                None => Ok(Vec::new()),
            };
            if *attachment_save_parent.peek() != parent {
                return;
            }
            match rows {
                Ok(rows) => attachment_save_folders.set(rows),
                Err(e) => error.set(Some(e)),
            }
            if let Ok(rows) = breadcrumb {
                attachment_save_breadcrumb.set(rows);
            }
            attachment_save_loading.set(false);
        });
    });

    use_future(move || async move {
        loop {
            gloo_timers::future::TimeoutFuture::new(MAIL_STATUS_POLL_MS).await;
            let account_id = selected_account.peek().clone();
            if account_id.is_empty() {
                continue;
            }
            let was_syncing = view.is_syncing();
            if let Ok(rows) = use_mail::list_accounts().await {
                accounts.set(rows);
            }
            if let Ok(rows) = use_mail::list_folders(&account_id).await {
                if view.is_account(&account_id) {
                    folders.set(rows);
                }
            }
            if was_syncing && !view.is_syncing() && !*syncing.peek() {
                let folder_id = selected_folder.peek().clone();
                if !folder_id.is_empty() && view.is_account(&account_id) {
                    view.refresh_messages(&account_id, &folder_id).await;
                }
            }
        }
    });

    let sync_selected_account = move |_| {
        let account_id = selected_account();
        if account_id.is_empty() {
            return;
        }
        spawn(async move {
            syncing.set(true);
            sync_status.set(Some("Syncing account".to_string()));
            error.set(None);
            match use_mail::sync_account(&account_id, Some(25)).await {
                Ok(result) => {
                    if let Some(message) = account_sync_error_notice(&result) {
                        error.set(Some(message));
                    }
                    view.reload_folders(&account_id).await;
                    let folder_id = selected_folder.peek().clone();
                    if !folder_id.is_empty() {
                        view.refresh_messages(&account_id, &folder_id).await;
                    }
                }
                Err(e) => error.set(Some(e)),
            }
            syncing.set(false);
            sync_status.set(None);
        });
    };
    let sync_selected_folder = move |_| {
        let account_id = selected_account();
        let folder_id = selected_folder();
        if account_id.is_empty() || folder_id.is_empty() {
            return;
        }
        spawn(async move {
            syncing.set(true);
            sync_status.set(Some("Syncing folder".to_string()));
            error.set(None);
            match use_mail::sync_folder(&account_id, &folder_id, Some(50)).await {
                Ok(result) => {
                    if let Some(message) = result.error {
                        error.set(Some(message));
                    }
                    view.reload_folders(&account_id).await;
                    view.refresh_messages(&account_id, &folder_id).await;
                }
                Err(e) => error.set(Some(e)),
            }
            syncing.set(false);
            sync_status.set(None);
        });
    };
    let mut open_folder = move |folder: MailFolderResponse| {
        view.select_folder(&folder.id);
        mobile_mail_pane.set(MailMobilePane::Messages);
        error.set(None);
        spawn(async move {
            view.refresh_messages(&folder.account_id, &folder.id).await;
            let is_empty = view.is_folder(&folder.account_id, &folder.id)
                && messages.peek().is_empty()
                && !*message_has_more.peek();
            if !is_empty || folder.sync_completed || *syncing.peek() || *backfilling_messages.peek()
            {
                return;
            }
            backfilling_messages.set(true);
            sync_status.set(Some("Syncing messages".to_string()));
            match use_mail::sync_folder(
                &folder.account_id,
                &folder.id,
                Some(MAIL_BACKFILL_PAGE_SIZE),
            )
            .await
            {
                Ok(_) => {
                    view.reload_folders(&folder.account_id).await;
                    view.refresh_messages(&folder.account_id, &folder.id).await;
                }
                Err(e) => error.set(Some(e)),
            }
            backfilling_messages.set(false);
            sync_status.set(None);
        });
    };
    let mutate = move |message: MailMessageSummaryResponse,
                       action: MailMessageMutationAction,
                       target: Option<String>| {
        spawn(async move {
            mutating_message.set(true);
            view.mutate(message, action, target).await;
            mutating_message.set(false);
        });
    };
    let mutate_selected = move |action: MailMessageMutationAction| {
        spawn(async move {
            bulk_mutating_messages.set(true);
            view.mutate_selected(action).await;
            bulk_mutating_messages.set(false);
        });
    };

    let accounts_snapshot = accounts();
    let identities_snapshot = identities();
    let folders_snapshot = sorted_mail_folders(&folders());
    let drafts_snapshot = drafts();
    let messages_snapshot = messages();
    let detail_snapshot = detail();
    let mobile_mail_pane_snapshot = mobile_mail_pane();
    let selected_account_id = selected_account();
    let selected_folder_id = selected_folder();
    let selected_message_id = selected_message();
    let selecting_messages_snapshot = selecting_messages();
    let selected_message_ids_snapshot = selected_message_ids();
    let selected_message_count = selected_message_ids_snapshot.len();
    let active_account = accounts_snapshot
        .iter()
        .find(|a| a.id == selected_account_id)
        .cloned();
    let active_folder = folders_snapshot
        .iter()
        .find(|f| f.id == selected_folder_id)
        .cloned();
    let active_identities = identities_snapshot
        .iter()
        .filter(|identity| identity.account_id == selected_account_id)
        .cloned()
        .collect::<Vec<_>>();
    let can_backfill_active_folder = active_folder
        .as_ref()
        .map(|folder| folder.selectable && !folder.sync_completed)
        .unwrap_or(false);
    let has_archive_target_for_active_folder = active_folder
        .as_ref()
        .map(|active| {
            folders_snapshot.iter().any(|folder| {
                folder.selectable
                    && folder.id != active.id
                    && matches!(
                        folder.role,
                        Some(MailFolderRole::Archive | MailFolderRole::AllMail)
                    )
            })
        })
        .unwrap_or(false);
    let has_trash_target_for_active_folder = active_folder
        .as_ref()
        .map(|active| {
            folders_snapshot.iter().any(|folder| {
                folder.selectable
                    && folder.id != active.id
                    && folder.role == Some(MailFolderRole::Trash)
            })
        })
        .unwrap_or(false);
    let background_sync_in_progress = active_account
        .as_ref()
        .map(|account| account.sync_in_progress)
        .unwrap_or(false)
        || folders_snapshot
            .iter()
            .any(|folder| folder.sync_in_progress);
    let sync_status_message = sync_status()
        .or_else(|| {
            if backfilling_messages() {
                Some("Syncing older messages".to_string())
            } else {
                None
            }
        })
        .or_else(|| {
            if syncing() {
                Some("Syncing mail".to_string())
            } else {
                None
            }
        })
        .or_else(|| {
            if background_sync_in_progress {
                Some("Syncing mail".to_string())
            } else {
                None
            }
        });
    let toast_offset = if sync_status_message.is_some() {
        "3.5rem"
    } else {
        "1rem"
    };

    let trigger_load_more_messages = move || {
        if *syncing.peek() || *loading_more_messages.peek() || *backfilling_messages.peek() {
            return;
        }
        let account_id = selected_account.peek().clone();
        let folder_id = selected_folder.peek().clone();
        if account_id.is_empty() || folder_id.is_empty() {
            return;
        }
        if let Some(cursor) = message_next_cursor.peek().clone() {
            spawn(async move {
                loading_more_messages.set(true);
                view.load_older(&account_id, &folder_id, Some(&cursor))
                    .await;
                loading_more_messages.set(false);
            });
            return;
        }
        let should_backfill = folders
            .peek()
            .iter()
            .any(|folder| folder.id == folder_id && folder.selectable && !folder.sync_completed);
        if !should_backfill {
            return;
        }
        let oldest = messages.peek().last().map(|m| m.uid.to_string());
        spawn(async move {
            backfilling_messages.set(true);
            sync_status.set(Some("Syncing older messages".to_string()));
            error.set(None);
            let limit = Some(MAIL_BACKFILL_PAGE_SIZE);
            match use_mail::sync_folder(&account_id, &folder_id, limit).await {
                Ok(_) => {
                    view.reload_folders(&account_id).await;
                    view.load_older(&account_id, &folder_id, oldest.as_deref())
                        .await;
                }
                Err(e) => error.set(Some(e)),
            }
            backfilling_messages.set(false);
            sync_status.set(None);
        });
    };
    let mark_read = move |whole_account: bool| {
        let account_id = selected_account.peek().clone();
        let folder_id = selected_folder.peek().clone();
        spawn(async move {
            bulk_mutating_messages.set(true);
            sync_status.set(Some("Marking messages read".to_string()));
            error.set(None);
            notice.set(None);
            let result = if whole_account {
                use_mail::mark_account_read(&account_id).await
            } else {
                use_mail::mark_folder_read(&account_id, &folder_id).await
            };
            match result {
                Ok(result) => {
                    if view.is_account(&account_id) {
                        folders.set(result.folders);
                    }
                    if view.is_folder(&account_id, &folder_id) {
                        view.mark_all_read();
                    }
                    if result.failed > 0 {
                        error.set(Some(format!(
                            "{} folder(s) could not be marked as read.",
                            result.failed
                        )));
                    } else if whole_account {
                        notice.set(Some("Account marked as read".to_string()));
                    } else {
                        notice.set(Some("Folder marked as read".to_string()));
                    }
                }
                Err(e) => error.set(Some(e)),
            }
            sync_status.set(None);
            bulk_mutating_messages.set(false);
        });
    };
    let mut answer = move |row: MailMessageDetailResponse,
                           to: Vec<MailAddressDto>,
                           cc: Vec<MailAddressDto>,
                           mode: MailComposeMode| {
        let quote = reply_quote_html(&row, &message_date(&row.message));
        open_compose(
            ComposeForm {
                identity_id: default_identity_id(&identities.peek(), &row.message.account_id),
                mode,
                source_message_id: Some(row.message.id.clone()),
                to: address_line(&to),
                cc: address_line(&cc),
                subject: reply_subject(&message_subject(&row.message)),
                in_reply_to: row.message.message_id.clone(),
                references: reply_references(&row.message),
                ..Default::default()
            },
            None,
            Some(quote),
            false,
        );
    };
    let delete_draft = move |draft_id: String| {
        spawn(async move {
            error.set(None);
            match use_mail::delete_draft(&draft_id).await {
                Ok(()) => drafts.write().retain(|draft| draft.id != draft_id),
                Err(e) => error.set(Some(e)),
            }
        });
    };
    let delete_identity = move |identity_id: String| {
        spawn(async move {
            deleting_identity_id.set(identity_id.clone());
            error.set(None);
            notice.set(None);
            match use_mail::delete_identity(&identity_id).await {
                Ok(()) => {
                    if *identity_editing_id.peek() == identity_id {
                        identity_editor_open.set(false);
                        identity_editing_id.set(String::new());
                    }
                    notice.set(Some("Identity deleted".to_string()));
                    match use_mail::list_identities().await {
                        Ok(rows) => identities.set(rows),
                        Err(e) => error.set(Some(e)),
                    }
                }
                Err(e) => error.set(Some(e)),
            }
            deleting_identity_id.set(String::new());
        });
    };
    let create_account = move |_| {
        let ports = parse_port(&imap_port(), "IMAP")
            .and_then(|imap| Ok((imap, parse_port(&smtp_port(), "SMTP")?)));
        let (imap_port, smtp_port) = match ports {
            Ok(ports) => ports,
            Err(e) => {
                error.set(Some(e));
                return;
            }
        };
        let email = email_address().trim().to_string();
        let or_email = |value: String| non_empty(&value).unwrap_or_else(|| email.clone());
        let req = CreateMailAccountRequest {
            display_name: or_email(display_name()),
            imap: MailServerSettings {
                host: imap_host().trim().to_string(),
                port: imap_port,
                security: security_from_value(&imap_security()),
                username: or_email(imap_username()),
            },
            smtp: MailServerSettings {
                host: smtp_host().trim().to_string(),
                port: smtp_port,
                security: security_from_value(&smtp_security()),
                username: or_email(smtp_username()),
            },
            email_address: email.clone(),
            sync_enabled: false,
            sync_interval_secs: None,
        };
        let pass = password();
        spawn(async move {
            creating.set(true);
            error.set(None);
            match use_mail::create_account(&req).await {
                Ok(account) => {
                    let stored = if pass.is_empty() {
                        Err(
                            "Enter its password in the account settings to receive mail."
                                .to_string(),
                        )
                    } else {
                        use_mail::set_credential(&account.id, &pass)
                            .await
                            .map_err(|e| {
                                format!(
                                    "Its password could not be stored, so enter it again in the account settings. {e}"
                                )
                            })
                    };
                    compose.set(None);
                    if let Ok(list) = use_mail::list_accounts().await {
                        accounts.set(list);
                    }
                    if let Ok(rows) = use_mail::list_identities().await {
                        identities.set(rows);
                    }
                    let was_first = selected_account.peek().is_empty();
                    view.select_account(&account.id);
                    let refreshed = match stored {
                        Ok(_) => use_mail::refresh_folders(&account.id).await,
                        Err(e) => Err(format!("The account was added. {e}")),
                    };
                    let failed = refreshed.is_err();
                    match refreshed {
                        Ok(rows) if view.is_account(&account.id) => folders.set(rows),
                        Ok(_) => {}
                        Err(e) => error.set(Some(e)),
                    }
                    let next = account_dirty.peek().0 + 1;
                    account_dirty.set(MailAccountDirtyTick(next));
                    // Going from `/mail` to an account's address builds the page
                    // anew, which would take the error away before it is read.
                    if view.is_account(&account.id) && !(was_first && failed) {
                        nav.replace(Route::MailAccount {
                            account_id: account.id.clone(),
                        });
                    }
                    show_setup.set(false);
                    reset_setup();
                }
                Err(e) => error.set(Some(e)),
            }
            creating.set(false);
        });
    };

    rsx! {
        div { class: "space-y-3",
            div { class: "flex flex-wrap items-center justify-between gap-2",
                div { class: "min-w-0",
                    h1 { class: "hidden text-2xl font-semibold tracking-normal lg:block", "Mail" }
                    div { class: "flex items-center gap-2 text-sm text-base-content/60",
                        if let Some(account) = active_account.as_ref() {
                            span { "{account.email_address}" }
                            button {
                                class: "btn btn-ghost btn-xs h-7 min-h-7 w-7 p-0",
                                title: "Account settings",
                                onclick: {
                                    let account = account.clone();
                                    move |_| {
                                        account_display_name.set(account.display_name.clone());
                                        account_email_address.set(account.email_address.clone());
                                        account_imap_host.set(account.imap.host.clone());
                                        account_imap_port.set(account.imap.port.to_string());
                                        account_imap_security.set(security_to_value(account.imap.security).to_string());
                                        account_imap_username.set(account.imap.username.clone());
                                        account_smtp_host.set(account.smtp.host.clone());
                                        account_smtp_port.set(account.smtp.port.to_string());
                                        account_smtp_security.set(security_to_value(account.smtp.security).to_string());
                                        account_smtp_username.set(account.smtp.username.clone());
                                        account_password.set(String::new());
                                        account_sync_enabled.set(account.sync_enabled);
                                        account_sync_interval_minutes.set(
                                            account
                                                .sync_interval_secs
                                                .map(sync_interval_minutes_value)
                                                .unwrap_or_default(),
                                        );
                                        account_sort_order.set(account.sort_order.to_string());
                                        confirming_account_delete.set(false);
                                        provider_diagnostics.set(None);
                                        loading_provider_diagnostics.set(false);
                                        identity_editor_open.set(false);
                                        identity_editing_id.set(String::new());
                                        identity_display_name.set(String::new());
                                        identity_email_address.set(String::new());
                                        identity_reply_to.set(String::new());
                                        identity_signature.set(String::new());
                                        identity_is_default.set(false);
                                        account_settings.set(Some(account.clone()));
                                    }
                                },
                                IconSettings { class: "h-3.5 w-3.5".to_string() }
                            }
                        } else {
                            span { "No account selected" }
                        }
                    }
                }
                div { class: "flex flex-wrap items-center gap-2",
                    button {
                        class: "btn btn-sm btn-primary gap-2",
                        disabled: selected_account_id.is_empty(),
                        onclick: move |_| {
                            let account_id = selected_account.peek().clone();
                            open_compose(
                                ComposeForm {
                                    identity_id: default_identity_id(&identities.peek(), &account_id),
                                    ..Default::default()
                                },
                                None,
                                None,
                                false,
                            );
                        },
                        IconSend { class: "w-4 h-4".to_string() }
                        span { "Compose" }
                    }
                    button {
                        class: "btn btn-sm btn-outline gap-2",
                        title: "Sync account",
                        "aria-label": "Sync account",
                        disabled: syncing() || refreshing_folders() || selected_account_id.is_empty(),
                        onclick: sync_selected_account,
                        if syncing() {
                            span { class: "loading loading-spinner loading-xs" }
                        } else {
                            IconRefreshCw { class: "w-4 h-4".to_string() }
                        }
                        span { class: "hidden sm:inline", "Sync account" }
                    }
                    button {
                        class: "btn btn-sm btn-outline gap-2",
                        title: "Add account",
                        "aria-label": "Add account",
                        onclick: move |_| {
                            reset_setup();
                            show_setup.set(true);
                        },
                        IconPlus { class: "w-4 h-4".to_string() }
                        span { class: "hidden sm:inline", "Add account" }
                    }
                }
            }

            if loading() {
                div { class: "flex h-80 items-center justify-center text-base-content/60",
                    span { class: "loading loading-spinner loading-md" }
                }
            } else if accounts_snapshot.is_empty() {
                div { class: "border border-base-300 bg-base-100 p-6 text-center",
                    IconMail { class: "mx-auto mb-3 h-10 w-10 text-base-content/50".to_string() }
                    h2 { class: "text-lg font-semibold", "Mail" }
                    div { class: "mt-3",
                        button {
                            class: "btn btn-primary btn-sm gap-2",
                            onclick: move |_| {
                            reset_setup();
                            show_setup.set(true);
                        },
                            IconPlus { class: "w-4 h-4".to_string() }
                            span { "Add account" }
                        }
                    }
                }
            } else {
                div { class: "grid min-h-0 grid-cols-1 gap-3 uc-mail-panes lg:grid-cols-[15rem_minmax(19rem,26rem)_minmax(0,1fr)]",
                    section { class: "{pane_class(MailMobilePane::Folders, mobile_mail_pane_snapshot)}",
                        if !drafts_snapshot.is_empty() {
                            div { class: "border-b border-base-300",
                                div { class: "flex items-center justify-between px-3 py-2",
                                    div { class: "text-xs font-semibold uppercase text-base-content/60", "Local drafts" }
                                    span { class: "badge badge-ghost badge-sm", "{drafts_snapshot.len()}" }
                                }
                                div { class: "max-h-40 overflow-y-auto p-1",
                                    for draft in drafts_snapshot.clone() {
                                        {
                                            let is_open = open_draft_id() == Some(draft.id.clone());
                                            let subject = draft_subject_label(&draft);
                                            let updated = local_time::date_time(&draft.updated_at);
                                            let for_delete = draft.clone();
                                            rsx! {
                                                div {
                                                    key: "{draft.id}",
                                                    class: if is_open {
                                                        "flex items-center gap-1 bg-primary/10 text-sm text-primary"
                                                    } else {
                                                        "flex items-center gap-1 text-sm hover:bg-base-200"
                                                    },
                                                    button {
                                                        class: "min-w-0 flex-1 px-2 py-1.5 text-left",
                                                        onclick: move |_| {
                                                            if is_open {
                                                                mobile_mail_pane.set(MailMobilePane::Detail);
                                                                return;
                                                            }
                                                            open_compose(ComposeForm::from_draft(&draft), Some(draft.clone()), None, false);
                                                        },
                                                        div { class: "truncate font-medium", "{subject}" }
                                                        div { class: "truncate text-xs text-base-content/50", "{updated}" }
                                                    }
                                                    button {
                                                        class: "btn btn-ghost btn-xs h-7 min-h-7 w-7 p-0",
                                                        title: "Delete draft",
                                                        "aria-label": "Delete draft {subject}",
                                                        disabled: is_open,
                                                        onclick: move |_| deleting_draft.set(Some(for_delete.clone())),
                                                        IconX { class: "h-3.5 w-3.5".to_string() }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        div { class: "flex items-center justify-between border-b border-base-300 px-3 py-2",
                            div { class: "text-xs font-semibold uppercase text-base-content/60", "Folders" }
                            button {
                                class: "btn btn-ghost btn-xs",
                                disabled: selected_account_id.is_empty() || syncing() || refreshing_folders(),
                                onclick: move |_| {
                                    let account_id = selected_account();
                                    if account_id.is_empty() {
                                        return;
                                    }
                                    spawn(async move {
                                        refreshing_folders.set(true);
                                        sync_status.set(Some("Refreshing folders".to_string()));
                                        error.set(None);
                                        match use_mail::refresh_folders(&account_id).await {
                                            Ok(rows) if view.is_account(&account_id) => folders.set(rows),
                                            Ok(_) => {}
                                            Err(e) => error.set(Some(e)),
                                        }
                                        refreshing_folders.set(false);
                                        sync_status.set(None);
                                    });
                                },
                                if refreshing_folders() {
                                    span { class: "loading loading-spinner loading-xs" }
                                } else {
                                    IconRefreshCw { class: "w-4 h-4".to_string() }
                                }
                            }
                        }
                        div { class: "min-h-0 flex-1 overflow-y-auto p-1",
                            if folders_snapshot.is_empty() {
                                div { class: "px-3 py-4 text-sm text-base-content/60", "No folders" }
                            }
                            for folder in folders_snapshot.clone() {
                                {
                                    let id = folder.id.clone();
                                    let active = id == selected_folder_id;
                                    let depth = folder_depth(&folder);
                                    let to_open = folder.clone();
                                    rsx! {
                                        div {
                                            key: "{id}",
                                            class: if active {
                                                "group flex w-full items-center gap-1 bg-primary/10 text-sm text-primary"
                                            } else if folder.selectable {
                                                "group flex w-full items-center gap-1 text-sm hover:bg-base-200"
                                            } else {
                                                "group flex w-full items-center gap-1 text-sm text-base-content/45"
                                            },
                                            style: "padding-left: {0.5 + depth as f32 * 1.0}rem",
                                            button {
                                                class: "flex min-w-0 flex-1 items-center gap-2 py-1.5 pr-1 text-left disabled:cursor-not-allowed",
                                                disabled: !folder.selectable,
                                                onclick: move |_| {
                                                    compose.set(None);
                                                    open_folder(to_open.clone());
                                                },
                                                IconFolder { class: "h-4 w-4".to_string() }
                                                span { class: "min-w-0 flex-1 truncate", "{folder.name}" }
                                                if let Some(label) = folder_role_label(folder.role) {
                                                    span {
                                                        class: if folder.role_source == MailFolderRoleSource::User {
                                                            "badge badge-primary badge-outline badge-xs"
                                                        } else {
                                                            "badge badge-ghost badge-xs"
                                                        },
                                                        "{label}"
                                                    }
                                                }
                                                if folder.unread_count > 0 {
                                                    span { class: "inline-flex min-w-5 shrink-0 items-center justify-center rounded-full bg-primary px-2 py-0.5 text-[11px] font-semibold leading-none text-primary-content",
                                                        "{folder.unread_count}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    section { class: "{pane_class(MailMobilePane::Messages, mobile_mail_pane_snapshot)}",
                        div {
                            class: if selecting_messages_snapshot {
                                "flex flex-col gap-2 border-b border-base-300 px-3 py-2"
                            } else {
                                "flex items-center justify-between gap-1 border-b border-base-300 px-3 py-2"
                            },
                            div { class: "flex min-w-0 items-center gap-2",
                                button {
                                    class: "btn btn-ghost btn-sm h-8 min-h-8 px-2 lg:hidden",
                                    title: "Folders",
                                    "aria-label": "Folders",
                                    onclick: move |_| mobile_mail_pane.set(MailMobilePane::Folders),
                                    IconChevronRight { class: "h-4 w-4 rotate-180".to_string() }
                                }
                                div { class: "min-w-0",
                                    div { class: "hidden text-xs font-semibold uppercase text-base-content/60 lg:block", "Messages" }
                                    div { class: "truncate text-sm",
                                        if let Some(folder) = active_folder.as_ref() {
                                            "{folder.display_path}"
                                        } else {
                                            "Select a folder"
                                        }
                                    }
                                }
                            }
                            if selecting_messages_snapshot {
                                div { class: "flex w-full flex-wrap items-center gap-1 border-t border-base-300 pt-2",
                                    span { class: "px-2 text-xs text-base-content/60", "{selected_message_count} selected" }
                                    button {
                                        class: "btn btn-ghost btn-sm h-8 min-h-8 px-2",
                                        disabled: bulk_mutating_messages(),
                                        onclick: move |_| selected_message_ids.set(Vec::new()),
                                        "Clear"
                                    }
                                    button {
                                        class: "btn btn-ghost btn-sm h-8 min-h-8 px-2",
                                        disabled: bulk_mutating_messages() || messages_snapshot.is_empty(),
                                        onclick: move |_| {
                                            let ids = messages.peek().iter().map(|message| message.id.clone()).collect();
                                            selected_message_ids.set(ids);
                                        },
                                        "All"
                                    }
                                    button {
                                        class: "btn btn-ghost btn-sm h-8 min-h-8 gap-1",
                                        disabled: bulk_mutating_messages() || selected_message_count == 0,
                                        onclick: move |_| mutate_selected(MailMessageMutationAction::MarkRead),
                                        IconEye { class: "h-4 w-4".to_string() }
                                        span { "Read" }
                                    }
                                    button {
                                        class: "btn btn-ghost btn-sm h-8 min-h-8 gap-1",
                                        disabled: bulk_mutating_messages() || selected_message_count == 0,
                                        onclick: move |_| mutate_selected(MailMessageMutationAction::MarkUnread),
                                        IconMail { class: "h-4 w-4".to_string() }
                                        span { "Unread" }
                                    }
                                    button {
                                        class: "btn btn-ghost btn-sm h-8 min-h-8 gap-1",
                                        disabled: bulk_mutating_messages()
                                            || selected_message_count == 0
                                            || !has_archive_target_for_active_folder,
                                        onclick: move |_| mutate_selected(MailMessageMutationAction::Archive),
                                        IconArchive { class: "h-4 w-4".to_string() }
                                        span { "Archive" }
                                    }
                                    button {
                                        class: "btn btn-ghost btn-sm h-8 min-h-8 gap-1 text-error",
                                        disabled: bulk_mutating_messages()
                                            || selected_message_count == 0
                                            || !has_trash_target_for_active_folder,
                                        onclick: move |_| mutate_selected(MailMessageMutationAction::Trash),
                                        IconTrash { class: "h-4 w-4".to_string() }
                                        span { "Trash" }
                                    }
                                    button {
                                        class: "btn btn-ghost btn-sm h-8 min-h-8 px-2",
                                        disabled: bulk_mutating_messages(),
                                        onclick: move |_| {
                                            selecting_messages.set(false);
                                            selected_message_ids.set(Vec::new());
                                        },
                                        "Done"
                                    }
                                }
                            } else {
                                div { class: "flex shrink-0 items-center gap-1",
                                    button {
                                        class: "btn btn-ghost btn-sm h-8 min-h-8 px-2",
                                        disabled: messages_snapshot.is_empty() || bulk_mutating_messages(),
                                        onclick: move |_| {
                                            selecting_messages.set(true);
                                            selected_message_ids.set(Vec::new());
                                        },
                                        "Select"
                                    }
                                    div { class: "dropdown dropdown-end",
                                        button {
                                            class: "btn btn-ghost btn-sm h-8 min-h-8 w-8 p-0",
                                            title: "More actions",
                                            disabled: selected_account_id.is_empty() || bulk_mutating_messages(),
                                            tabindex: "0",
                                            IconMoreVertical { class: "h-4 w-4".to_string() }
                                        }
                                        ul {
                                            class: "menu dropdown-content bg-base-100 rounded-box z-50 mt-2 w-52 border border-base-300 p-1 shadow",
                                            tabindex: "0",
                                            li {
                                                button {
                                                    disabled: selected_folder_id.is_empty() || bulk_mutating_messages(),
                                                    onclick: move |_| mark_read(false),
                                                    "Mark folder as read"
                                                }
                                            }
                                            li {
                                                button {
                                                    disabled: selected_account_id.is_empty() || bulk_mutating_messages(),
                                                    onclick: move |_| mark_read(true),
                                                    "Mark account as read"
                                                }
                                            }
                                        }
                                    }
                                    button {
                                        class: "btn btn-ghost btn-sm h-8 min-h-8 w-8 p-0",
                                        title: "Folder settings",
                                        disabled: active_folder.is_none(),
                                        onclick: {
                                            let active_folder = active_folder.clone();
                                            move |_| {
                                                if let Some(folder) = active_folder.clone() {
                                                    folder_role_value.set(folder_role_value_for(&folder));
                                                    folder_sync_enabled.set(folder.sync_enabled);
                                                    settings_folder.set(Some(folder));
                                                }
                                            }
                                        },
                                        IconSettings { class: "h-4 w-4".to_string() }
                                    }
                                    button {
                                        class: "btn btn-sm btn-outline gap-2",
                                        disabled: selected_folder_id.is_empty() || syncing() || refreshing_folders(),
                                        title: "Sync folder",
                                        "aria-label": "Sync folder",
                                        onclick: sync_selected_folder,
                                        if syncing() {
                                            span { class: "loading loading-spinner loading-xs" }
                                        } else {
                                            IconRefreshCw { class: "w-4 h-4".to_string() }
                                        }
                                        span { class: "hidden sm:inline", "Sync" }
                                    }
                                }
                            }
                        }
                        div { class: "min-h-0 flex-1 overflow-y-auto",
                            if messages_snapshot.is_empty() {
                                div { class: "flex h-52 flex-col items-center justify-center gap-3 px-4 text-sm text-base-content/60",
                                    div { "No cached messages" }
                                    if can_backfill_active_folder {
                                        button {
                                            class: "btn btn-sm btn-outline",
                                            disabled: syncing() || backfilling_messages(),
                                            onclick: move |_| trigger_load_more_messages(),
                                            if backfilling_messages() {
                                                span { class: "loading loading-spinner loading-xs" }
                                                span { "Syncing messages" }
                                            } else {
                                                span { "Sync messages" }
                                            }
                                        }
                                    }
                                }
                            }
                            for message in messages_snapshot.clone() {
                                {
                                    let id = message.id.clone();
                                    let active = id == selected_message_id;
                                    let selected_for_bulk =
                                        selected_message_ids_snapshot.contains(&id);
                                    let is_seen = message_has_flag(&message, "\\Seen");
                                    let is_flagged = message_has_flag(&message, "\\Flagged");
                                    let subject_class = if is_seen {
                                        "min-w-0 flex-1 truncate text-sm font-medium"
                                    } else {
                                        "min-w-0 flex-1 truncate text-sm font-semibold"
                                    };
                                    rsx! {
                                        button {
                                            key: "{id}",
                                            class: if selected_for_bulk {
                                                "block w-full border-l-4 border-primary bg-primary/10 px-3 py-3 text-left"
                                            } else if active {
                                                "block w-full border-l-4 border-primary bg-primary/10 px-3 py-3 text-left"
                                            } else if !is_seen {
                                                "block w-full border-l-4 border-transparent bg-base-200/50 px-3 py-3 text-left hover:bg-base-200"
                                            } else {
                                                "block w-full border-l-4 border-transparent px-3 py-3 text-left hover:bg-base-200"
                                            },
                                            onclick: move |_| {
                                                if *selecting_messages.peek() {
                                                    let mut ids = selected_message_ids.write();
                                                    match ids.iter().position(|selected| *selected == id) {
                                                        Some(index) => {
                                                            ids.remove(index);
                                                        }
                                                        None => ids.push(id.clone()),
                                                    }
                                                    return;
                                                }
                                                compose.set(None);
                                                spawn(view.open_message(id.clone()));
                                            },
                                            div { class: "flex items-start justify-between gap-2",
                                                if selecting_messages_snapshot {
                                                    span {
                                                        class: if selected_for_bulk {
                                                            "mt-0.5 flex h-4 w-4 items-center justify-center rounded border border-primary bg-primary text-primary-content"
                                                        } else {
                                                            "mt-0.5 h-4 w-4 rounded border border-base-content/30 bg-base-100"
                                                        },
                                                        if selected_for_bulk {
                                                            IconCheck { class: "h-3 w-3".to_string() }
                                                        }
                                                    }
                                                }
                                                div { class: "min-w-0 flex-1",
                                                    div { class: "flex min-w-0 items-center gap-2",
                                                        if !is_seen {
                                                            span { class: "h-2 w-2 rounded-full bg-primary", title: "Unread" }
                                                        }
                                                        if is_flagged {
                                                            IconStar { class: "h-3.5 w-3.5 text-warning".to_string() }
                                                        }
                                                        div { class: "{subject_class}", "{message_subject(&message)}" }
                                                    }
                                                    div { class: "truncate text-xs text-base-content/60", "{message_sender(&message)}" }
                                                }
                                                div { class: "flex shrink-0 items-center gap-1 text-xs text-base-content/50",
                                                    if message.has_attachments {
                                                        IconPaperclip { class: "h-3.5 w-3.5".to_string() }
                                                    }
                                                    span { "{message_date(&message)}" }
                                                }
                                            }
                                            div { class: "mt-1 line-clamp-2 text-xs text-base-content/60",
                                                "{message.snippet.clone().unwrap_or_default()}"
                                            }
                                        }
                                    }
                                }
                            }
                            if !messages_snapshot.is_empty() {
                                if loading_more_messages() {
                                    div { class: "flex items-center justify-center gap-2 border-t border-base-300 px-3 py-3 text-xs text-base-content/60",
                                        span { class: "loading loading-spinner loading-xs" }
                                        span { "Loading cached messages" }
                                    }
                                } else if backfilling_messages() {
                                    div { class: "flex items-center justify-center gap-2 border-t border-base-300 px-3 py-3 text-xs text-base-content/60",
                                        span { class: "loading loading-spinner loading-xs" }
                                        span { "Syncing older messages" }
                                    }
                                } else if message_has_more() || can_backfill_active_folder {
                                    ScrollSentinel { on_visible: move |_| trigger_load_more_messages() }
                                    div { class: "flex justify-center border-t border-base-300 px-3 py-3",
                                        button {
                                            class: "btn btn-sm btn-ghost",
                                            disabled: syncing(),
                                            onclick: move |_| trigger_load_more_messages(),
                                            if message_has_more() {
                                                "Load more"
                                            } else {
                                                "Sync older messages"
                                            }
                                        }
                                    }
                                } else if active_folder.is_some() {
                                    div { class: "border-t border-base-300 px-3 py-3 text-center text-xs text-base-content/50",
                                        "No more messages"
                                    }
                                }
                            }
                        }
                    }

                    section { class: "{pane_class(MailMobilePane::Detail, mobile_mail_pane_snapshot)}",
                        for start in compose() {
                            ComposeWindow {
                                key: "{start.session}",
                                start: start.clone(),
                                identities: active_identities.clone(),
                                drafts,
                                open_draft_id,
                                error,
                                notice,
                                on_close: move |_| close_compose(),
                            }
                        }
                        if compose.read().is_some() {
                        } else if loading_detail() {
                            div { class: "flex items-center gap-2 border-b border-base-300 px-4 py-3 lg:hidden",
                                button {
                                    class: "btn btn-ghost btn-sm h-8 min-h-8 px-2",
                                    onclick: move |_| mobile_mail_pane.set(MailMobilePane::Messages),
                                    IconChevronRight { class: "h-4 w-4 rotate-180".to_string() }
                                    span { "Messages" }
                                }
                            }
                            div { class: "flex flex-1 items-center justify-center",
                                span { class: "loading loading-spinner loading-md" }
                            }
                        } else if let Some(row) = detail_snapshot {
                            {
                                let is_seen = message_has_flag(&row.message, "\\Seen");
                                let is_flagged = message_has_flag(&row.message, "\\Flagged");
                                let has_archive_target = folders_snapshot.iter().any(|folder| {
                                    folder.selectable
                                        && folder.id != row.message.folder_id
                                        && matches!(folder.role, Some(MailFolderRole::Archive | MailFolderRole::AllMail))
                                });
                                let has_trash_target = folders_snapshot.iter().any(|folder| {
                                    folder.selectable
                                        && folder.id != row.message.folder_id
                                        && folder.role == Some(MailFolderRole::Trash)
                                });
                                let seen_label = if is_seen { "Unread" } else { "Read" };
                                let star_label = if is_flagged { "Unstar" } else { "Star" };
                                let own_addresses =
                                    own_addresses(active_account.as_ref(), &active_identities);
                                rsx! {
                                    div { class: "border-b border-base-300 px-4 py-3",
                                        div { class: "flex flex-col gap-3",
                                            div { class: "flex min-w-0 items-start gap-2",
                                                div { class: "min-w-0",
                                                    div { class: "text-lg font-semibold", "{message_subject(&row.message)}" }
                                                    div { class: "mt-2 grid gap-1 text-sm text-base-content/70",
                                                        div { "From: {message_sender(&row.message)}" }
                                                        div { "To: {message_recipients(&row.message)}" }
                                                        div { "Date: {message_date(&row.message)}" }
                                                    }
                                                }
                                            }
                                            div { class: "order-first flex flex-wrap items-center gap-1",
                                                button {
                                                    class: "btn btn-ghost btn-sm h-8 min-h-8 px-2 lg:hidden",
                                                    title: "Messages",
                                                    "aria-label": "Messages",
                                                    onclick: move |_| mobile_mail_pane.set(MailMobilePane::Messages),
                                                    IconChevronRight { class: "h-4 w-4 rotate-180".to_string() }
                                                }
                                                button {
                                                    class: "btn btn-ghost btn-sm h-8 min-h-8 gap-1",
                                                    title: "Reply",
                                                    onclick: {
                                                        let (row, own) = (row.clone(), own_addresses.clone());
                                                        move |_| answer(row.clone(), reply_recipients(&row.message, &own), Vec::new(), MailComposeMode::Reply)
                                                    },
                                                    IconReply { class: "h-4 w-4".to_string() }
                                                    span { "Reply" }
                                                }
                                                button {
                                                    class: "btn btn-ghost btn-sm h-8 min-h-8 gap-1",
                                                    title: "Reply all",
                                                    onclick: {
                                                        let (row, own) = (row.clone(), own_addresses.clone());
                                                        move |_| {
                                                            let (to, cc) = reply_all_recipients(&row.message, &own);
                                                            answer(row.clone(), to, cc, MailComposeMode::ReplyAll);
                                                        }
                                                    },
                                                    IconReplyAll { class: "h-4 w-4".to_string() }
                                                    span { "All" }
                                                }
                                                button {
                                                    class: "btn btn-ghost btn-sm h-8 min-h-8 gap-1",
                                                    title: "Forward",
                                                    onclick: {
                                                        let row = row.clone();
                                                        move |_| {
                                                            let quote = forward_quote_html(&row, &message_date(&row.message));
                                                            open_compose(
                                                                ComposeForm {
                                                                    identity_id: default_identity_id(&identities.peek(), &row.message.account_id),
                                                                    mode: MailComposeMode::Forward,
                                                                    source_message_id: Some(row.message.id.clone()),
                                                                    subject: forward_subject(&message_subject(&row.message)),
                                                                    ..Default::default()
                                                                },
                                                                None,
                                                                Some(quote),
                                                                !row.attachments.is_empty(),
                                                            );
                                                        }
                                                    },
                                                    IconForward { class: "h-4 w-4".to_string() }
                                                    span { "Forward" }
                                                }
                                                button {
                                                    class: "btn btn-ghost btn-sm h-8 min-h-8 gap-1",
                                                    title: if is_seen { "Mark unread" } else { "Mark read" },
                                                    disabled: mutating_message(),
                                                    onclick: {
                                                        let message = row.message.clone();
                                                        let action = if is_seen {
                                                            MailMessageMutationAction::MarkUnread
                                                        } else {
                                                            MailMessageMutationAction::MarkRead
                                                        };
                                                        move |_| mutate(message.clone(), action, None)
                                                    },
                                                    if mutating_message() {
                                                        span { class: "loading loading-spinner loading-xs" }
                                                    } else {
                                                        IconEye { class: "h-4 w-4".to_string() }
                                                    }
                                                    span { "{seen_label}" }
                                                }
                                                button {
                                                    class: if is_flagged {
                                                        "btn btn-ghost btn-sm h-8 min-h-8 gap-1 text-warning"
                                                    } else {
                                                        "btn btn-ghost btn-sm h-8 min-h-8 gap-1"
                                                    },
                                                    title: if is_flagged { "Remove star" } else { "Star" },
                                                    disabled: mutating_message(),
                                                    onclick: {
                                                        let message = row.message.clone();
                                                        let action = if is_flagged {
                                                            MailMessageMutationAction::Unstar
                                                        } else {
                                                            MailMessageMutationAction::Star
                                                        };
                                                        move |_| mutate(message.clone(), action, None)
                                                    },
                                                    IconStar { class: "h-4 w-4".to_string() }
                                                    span { "{star_label}" }
                                                }
                                                button {
                                                    class: "btn btn-ghost btn-sm h-8 min-h-8 gap-1",
                                                    title: "Archive",
                                                    disabled: mutating_message() || !has_archive_target,
                                                    onclick: {
                                                        let message = row.message.clone();
                                                        move |_| mutate(message.clone(), MailMessageMutationAction::Archive, None)
                                                    },
                                                    IconArchive { class: "h-4 w-4".to_string() }
                                                    span { "Archive" }
                                                }
                                                button {
                                                    class: "btn btn-ghost btn-sm h-8 min-h-8 gap-1 text-error",
                                                    title: "Move to trash",
                                                    disabled: mutating_message() || !has_trash_target,
                                                    onclick: {
                                                        let message = row.message.clone();
                                                        move |_| mutate(message.clone(), MailMessageMutationAction::Trash, None)
                                                    },
                                                    IconTrash { class: "h-4 w-4".to_string() }
                                                    span { "Trash" }
                                                }
                                                div { class: "join",
                                                    select {
                                                        class: "select select-bordered select-sm join-item h-8 min-h-8 max-w-40",
                                                        "aria-label": "Move to folder",
                                                        disabled: mutating_message(),
                                                        onchange: move |e| move_target_folder.set(e.value()),
                                                        option { value: "", selected: move_target_folder().is_empty(), "Move to..." }
                                                        for folder in folders_snapshot.iter().filter(|folder| folder.selectable && folder.id != row.message.folder_id) {
                                                            option {
                                                                key: "{folder.id}",
                                                                value: "{folder.id}",
                                                                selected: move_target_folder() == folder.id,
                                                                "{folder.display_path}"
                                                            }
                                                        }
                                                    }
                                                    button {
                                                        class: "btn btn-outline btn-sm join-item h-8 min-h-8 px-2",
                                                        title: "Move",
                                                        disabled: mutating_message() || move_target_folder().is_empty(),
                                                        onclick: {
                                                            let message = row.message.clone();
                                                            move |_| mutate(message.clone(), MailMessageMutationAction::Move, Some(move_target_folder()))
                                                        },
                                                        IconMoveRight { class: "h-4 w-4".to_string() }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    div { class: "min-h-0 flex-1 overflow-y-auto p-4",
                                        if !row.attachments.is_empty() {
                                            div { class: "mb-4 rounded border border-base-300 bg-base-200/60 p-3",
                                                div { class: "mb-2 text-xs font-semibold uppercase text-base-content/60",
                                                    "Attachments"
                                                }
                                                div { class: "grid gap-2",
                                                    for attachment in row.attachments.clone() {
                                                        {
                                                            let name = mail_attachment_name(&attachment);
                                                            let meta = mail_attachment_meta(&attachment);
                                                    let mime = attachment.content_type.clone().unwrap_or_else(|| "application/octet-stream".to_string());
                                                    let (open_path, open_name, open_mime) = (format!("/mail/attachments/{}/open", attachment.id), name.clone(), mime.clone());
                                                    let (download_path, download_name) = (format!("/mail/attachments/{}/download", attachment.id), name.clone());
                                                            let attachment_for_save = attachment.clone();
                                                            rsx! {
                                                                div {
                                                                    class: "flex items-center gap-3 rounded border border-base-300 bg-base-100 px-3 py-2 text-sm",
                                                                    IconFileText { class: "h-4 w-4 text-base-content/60".to_string() }
                                                                    div { class: "min-w-0 flex-1",
                                                                        div { class: "truncate font-medium", "{name}" }
                                                                        div { class: "truncate text-xs text-base-content/50", "{meta}" }
                                                                    }
                                                                    div { class: "flex shrink-0 items-center gap-1",
                                                                        button {
                                                                            class: "btn btn-ghost btn-xs h-8 min-h-8 px-2",
                                                                            title: "Open attachment",
                                                                            "aria-label": "Open {name}",
                                                                            onclick: move |_| api::open_external_file(&open_path, &open_name, &open_mime),
                                                                            IconEye { class: "h-4 w-4".to_string() }
                                                                        }
                                                                        button {
                                                                            class: "btn btn-ghost btn-xs h-8 min-h-8 px-2",
                                                                            title: "Download attachment",
                                                                            "aria-label": "Download {name}",
                                                                            onclick: move |_| api::download_external_file(&download_path, &download_name, &mime),
                                                                            IconDownload { class: "h-4 w-4".to_string() }
                                                                        }
                                                                        button {
                                                                            class: "btn btn-ghost btn-xs h-8 min-h-8 px-2",
                                                                            title: "Save to Files",
                                                                            onclick: move |_| {
                                                                                attachment_save_parent.set(None);
                                                                                attachment_save_folders.set(Vec::new());
                                                                                attachment_save_breadcrumb.set(Vec::new());
                                                                                saving_attachment.set(Some(attachment_for_save.clone()));
                                                                            },
                                                                            IconFolderOpen { class: "h-4 w-4".to_string() }
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        if let Some(body) = row.body_html.as_ref() {
                                            MailMessageHtmlBody {
                                                body: body.clone(),
                                                message_id: row.message.id.clone(),
                                                remote_images_loaded_messages,
                                            }
                                        } else if let Some(body) = row.body_text.as_ref() {
                                            pre { class: "whitespace-pre-wrap break-words font-sans text-sm leading-6", "{body}" }
                                        } else {
                                            div { class: "flex h-full items-center justify-center text-sm text-base-content/60",
                                                "Body unavailable"
                                            }
                                        }
                                    }
                                }
                            }
                        } else {
                            div { class: "flex flex-1 flex-col items-center justify-center gap-2 text-base-content/60",
                                IconFileText { class: "h-8 w-8".to_string() }
                                div { class: "text-sm", "Select a message" }
                                button {
                                    class: "btn btn-sm btn-ghost lg:hidden",
                                    onclick: move |_| mobile_mail_pane.set(MailMobilePane::Messages),
                                    "Back to messages"
                                }
                            }
                        }
                    }
                }
            }

            if let Some(attachment) = saving_attachment() {
                {
                    let attachment_name = mail_attachment_name(&attachment);
                    let attachment_meta = mail_attachment_meta(&attachment);
                    let destination_label = attachment_save_breadcrumb()
                        .last()
                        .map(|folder| folder.name.clone())
                        .unwrap_or_else(|| "Files".to_string());
                    rsx! {
                        div { class: "modal modal-open",
                            div {
                                class: "modal-box max-w-md",
                                onclick: move |event| event.stop_propagation(),

                                h2 { class: "text-lg font-semibold", "Save Attachment" }
                                div { class: "mt-2 rounded border border-base-300 bg-base-200/60 px-3 py-2 text-sm",
                                    div { class: "truncate font-medium", "{attachment_name}" }
                                    div { class: "truncate text-xs text-base-content/50", "{attachment_meta}" }
                                }

                                div { class: "mt-4 text-sm breadcrumbs px-0",
                                    ul {
                                        li {
                                            a {
                                                class: "cursor-pointer",
                                                onclick: move |_| attachment_save_parent.set(None),
                                                "Files"
                                            }
                                        }
                                        for folder in attachment_save_breadcrumb() {
                                            li {
                                                a {
                                                    class: "cursor-pointer",
                                                    onclick: {
                                                        let id = folder.id.clone();
                                                        move |_| attachment_save_parent.set(Some(id.clone()))
                                                    },
                                                    "{folder.name}"
                                                }
                                            }
                                        }
                                    }
                                }

                                div { class: "min-h-32 max-h-64 overflow-y-auto rounded border border-base-300",
                                    if attachment_save_loading() {
                                        div { class: "flex h-32 items-center justify-center",
                                            span { class: "loading loading-spinner loading-md" }
                                        }
                                    } else if attachment_save_folders().is_empty() {
                                        div { class: "flex h-32 items-center justify-center text-sm text-base-content/40",
                                            "No subfolders here"
                                        }
                                    } else {
                                        ul { class: "menu menu-sm p-1",
                                            for folder in attachment_save_folders() {
                                                li {
                                                    a {
                                                        onclick: {
                                                            let id = folder.id.clone();
                                                            move |_| attachment_save_parent.set(Some(id.clone()))
                                                        },
                                                        IconFolder {}
                                                        span { "{folder.name}" }
                                                        IconChevronRight { class: "ml-auto h-4 w-4 opacity-40".to_string() }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                div { class: "mt-3 text-xs text-base-content/60",
                                    "Destination: {destination_label}"
                                }

                                div { class: "modal-action",
                                    button {
                                        class: "btn btn-ghost",
                                        disabled: attachment_save_busy(),
                                        onclick: move |_| saving_attachment.set(None),
                                        "Cancel"
                                    }
                                    button {
                                        class: "btn btn-primary gap-2",
                                        disabled: attachment_save_busy(),
                                        onclick: {
                                            let attachment_id = attachment.id.clone();
                                            move |_| {
                                                let attachment_id = attachment_id.clone();
                                                let parent = attachment_save_parent();
                                                spawn(async move {
                                                    attachment_save_busy.set(true);
                                                    error.set(None);
                                                    notice.set(None);
                                                    match use_mail::save_attachment(
                                                        &attachment_id,
                                                        parent.as_deref(),
                                                        None,
                                                    ).await {
                                                        Ok(file) => {
                                                            notice.set(Some(format!("Saved {} to Files", file.name)));
                                                            saving_attachment.set(None);
                                                        }
                                                        Err(e) => error.set(Some(e)),
                                                    }
                                                    attachment_save_busy.set(false);
                                                });
                                            }
                                        },
                                        if attachment_save_busy() {
                                            span { class: "loading loading-spinner loading-xs" }
                                        } else {
                                            IconFolderOpen { class: "h-4 w-4".to_string() }
                                        }
                                        span { "Save Here" }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if show_setup() {
                div { class: "modal modal-open",
                    div { class: "modal-box max-w-4xl",
                        h2 { class: "text-xl font-semibold", "Mail account" }
                        div { class: "mt-4 grid gap-4 md:grid-cols-2",
                            label { class: "form-control",
                                span { class: "label-text", "Display name" }
                                input { class: "input input-bordered", value: "{display_name}", oninput: move |e| display_name.set(e.value()) }
                            }
                            label { class: "form-control",
                                span { class: "label-text", "Email address" }
                                input { class: "input input-bordered", r#type: "email", value: "{email_address}", oninput: move |e| email_address.set(e.value()) }
                            }
                            label { class: "form-control",
                                span { class: "label-text", "IMAP host" }
                                input { class: "input input-bordered", value: "{imap_host}", oninput: move |e| imap_host.set(e.value()) }
                            }
                            label { class: "form-control",
                                span { class: "label-text", "IMAP username" }
                                input { class: "input input-bordered", value: "{imap_username}", oninput: move |e| imap_username.set(e.value()) }
                            }
                            div { class: "grid grid-cols-[1fr_9rem] gap-3",
                                label { class: "form-control",
                                    span { class: "label-text", "IMAP security" }
                                    select { class: "select select-bordered", onchange: move |e| imap_security.set(e.value()),
                                        option { value: "tls", selected: imap_security() == "tls", "TLS" }
                                        option { value: "start_tls", selected: imap_security() == "start_tls", "STARTTLS" }
                                        option { value: "plain", selected: imap_security() == "plain", "Plain" }
                                    }
                                }
                                label { class: "form-control",
                                    span { class: "label-text", "Port" }
                                    input { class: "input input-bordered", value: "{imap_port}", oninput: move |e| imap_port.set(e.value()) }
                                }
                            }
                            label { class: "form-control",
                                span { class: "label-text", "SMTP host" }
                                input { class: "input input-bordered", value: "{smtp_host}", oninput: move |e| smtp_host.set(e.value()) }
                            }
                            label { class: "form-control",
                                span { class: "label-text", "SMTP username" }
                                input { class: "input input-bordered", value: "{smtp_username}", oninput: move |e| smtp_username.set(e.value()) }
                            }
                            div { class: "grid grid-cols-[1fr_9rem] gap-3",
                                label { class: "form-control",
                                    span { class: "label-text", "SMTP security" }
                                    select { class: "select select-bordered", onchange: move |e| smtp_security.set(e.value()),
                                        option { value: "tls", selected: smtp_security() == "tls", "TLS" }
                                        option { value: "start_tls", selected: smtp_security() == "start_tls", "STARTTLS" }
                                        option { value: "plain", selected: smtp_security() == "plain", "Plain" }
                                    }
                                }
                                label { class: "form-control",
                                    span { class: "label-text", "Port" }
                                    input { class: "input input-bordered", value: "{smtp_port}", oninput: move |e| smtp_port.set(e.value()) }
                                }
                            }
                            label { class: "form-control md:col-span-2",
                                span { class: "label-text", "App password" }
                                input { class: "input input-bordered", r#type: "password", value: "{password}", oninput: move |e| password.set(e.value()) }
                            }
                        }
                        div { class: "modal-action",
                            button { class: "btn", disabled: creating(), onclick: move |_| show_setup.set(false), "Cancel" }
                            button {
                                class: "btn btn-primary",
                                disabled: creating(),
                                onclick: create_account,
                                if creating() {
                                    span { class: "loading loading-spinner loading-xs" }
                                }
                                "Create"
                            }
                        }
                    }
                    div { class: "modal-backdrop" }
                }
            }

            if let Some(account) = account_settings() {
                {
                    let account_id = account.id.clone();
                    let account_identities = identities_snapshot
                        .iter()
                        .filter(|identity| identity.account_id == account_id)
                        .cloned()
                        .collect::<Vec<_>>();
                    let diagnostics_for_account = {
                        let id = account_id.clone();
                        provider_diagnostics().filter(|diagnostics| diagnostics.account_id == id)
                    };
                    rsx! {
                        div { class: "modal modal-open",
                            div { class: "modal-box max-w-4xl",
                                h2 { class: "text-xl font-semibold", "Account settings" }
                                div { class: "mt-1 truncate text-sm text-base-content/60", "{account.email_address}" }

                                div { class: "mt-4 grid gap-4 md:grid-cols-2",
                                    label { class: "form-control",
                                        span { class: "label-text", "Display name" }
                                        input {
                                            class: "input input-bordered",
                                            value: "{account_display_name()}",
                                            oninput: move |e| account_display_name.set(e.value()),
                                        }
                                    }
                                    label { class: "form-control",
                                        span { class: "label-text", "Email address" }
                                        input {
                                            class: "input input-bordered",
                                            r#type: "email",
                                            value: "{account_email_address()}",
                                            oninput: move |e| account_email_address.set(e.value()),
                                        }
                                    }
                                    label { class: "form-control",
                                        span { class: "label-text", "IMAP host" }
                                        input {
                                            class: "input input-bordered",
                                            value: "{account_imap_host()}",
                                            oninput: move |e| account_imap_host.set(e.value()),
                                        }
                                    }
                                    label { class: "form-control",
                                        span { class: "label-text", "IMAP username" }
                                        input {
                                            class: "input input-bordered",
                                            value: "{account_imap_username()}",
                                            oninput: move |e| account_imap_username.set(e.value()),
                                        }
                                    }
                                    div { class: "grid grid-cols-[1fr_9rem] gap-3",
                                        label { class: "form-control",
                                            span { class: "label-text", "IMAP security" }
                                            select {
                                                class: "select select-bordered",
                                                onchange: move |e| account_imap_security.set(e.value()),
                                                option { value: "tls", selected: account_imap_security() == "tls", "TLS" }
                                                option { value: "start_tls", selected: account_imap_security() == "start_tls", "STARTTLS" }
                                                option { value: "plain", selected: account_imap_security() == "plain", "Plain" }
                                            }
                                        }
                                        label { class: "form-control",
                                            span { class: "label-text", "Port" }
                                            input {
                                                class: "input input-bordered",
                                                value: "{account_imap_port()}",
                                                oninput: move |e| account_imap_port.set(e.value()),
                                            }
                                        }
                                    }
                                    label { class: "form-control",
                                        span { class: "label-text", "SMTP host" }
                                        input {
                                            class: "input input-bordered",
                                            value: "{account_smtp_host()}",
                                            oninput: move |e| account_smtp_host.set(e.value()),
                                        }
                                    }
                                    label { class: "form-control",
                                        span { class: "label-text", "SMTP username" }
                                        input {
                                            class: "input input-bordered",
                                            value: "{account_smtp_username()}",
                                            oninput: move |e| account_smtp_username.set(e.value()),
                                        }
                                    }
                                    div { class: "grid grid-cols-[1fr_9rem] gap-3",
                                        label { class: "form-control",
                                            span { class: "label-text", "SMTP security" }
                                            select {
                                                class: "select select-bordered",
                                                onchange: move |e| account_smtp_security.set(e.value()),
                                                option { value: "tls", selected: account_smtp_security() == "tls", "TLS" }
                                                option { value: "start_tls", selected: account_smtp_security() == "start_tls", "STARTTLS" }
                                                option { value: "plain", selected: account_smtp_security() == "plain", "Plain" }
                                            }
                                        }
                                        label { class: "form-control",
                                            span { class: "label-text", "Port" }
                                            input {
                                                class: "input input-bordered",
                                                value: "{account_smtp_port()}",
                                                oninput: move |e| account_smtp_port.set(e.value()),
                                            }
                                        }
                                    }
                                    label { class: "form-control md:col-span-2",
                                        span { class: "label-text", "New app password" }
                                        input {
                                            class: "input input-bordered",
                                            r#type: "password",
                                            value: "{account_password()}",
                                            placeholder: "Leave empty to keep the stored credential",
                                            oninput: move |e| account_password.set(e.value()),
                                        }
                                    }
                                    label { class: "label cursor-pointer justify-start gap-3 rounded border border-base-300 px-3",
                                        input {
                                            class: "toggle toggle-sm",
                                            r#type: "checkbox",
                                            checked: account_sync_enabled(),
                                            onchange: move |e| account_sync_enabled.set(e.checked()),
                                        }
                                        span {
                                            span { class: "block text-sm font-medium", "Automatic sync" }
                                            span { class: "block text-xs text-base-content/60", "Periodically sync this account in the background. Manual sync remains available." }
                                        }
                                    }
                                    label { class: "form-control",
                                        span { class: "label-text", "Sync interval" }
                                        input {
                                            class: "input input-bordered",
                                            r#type: "number",
                                            min: "{MAIL_MIN_SYNC_INTERVAL_MINUTES}",
                                            max: "{MAIL_MAX_SYNC_INTERVAL_MINUTES}",
                                            value: "{account_sync_interval_minutes()}",
                                            placeholder: "Server default",
                                            oninput: move |e| account_sync_interval_minutes.set(e.value()),
                                        }
                                        span { class: "label-text-alt text-base-content/60", "Minutes; blank uses the server default." }
                                    }
                                    label { class: "form-control",
                                        span { class: "label-text", "List order" }
                                        input {
                                            class: "input input-bordered",
                                            r#type: "number",
                                            value: "{account_sort_order()}",
                                            placeholder: "0",
                                            oninput: move |e| account_sort_order.set(e.value()),
                                        }
                                        span { class: "label-text-alt text-base-content/60", "Lower numbers appear first in the account list." }
                                    }
                                }

                                div { class: "mt-6 border-t border-base-300 pt-5",
                                    div { class: "flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between",
                                        div {
                                            div { class: "text-sm font-semibold", "Provider diagnostics" }
                                        }
                                        button {
                                            class: "btn btn-sm btn-outline gap-2",
                                            disabled: loading_provider_diagnostics(),
                                            onclick: {
                                                let account_id = account_id.clone();
                                                move |_| {
                                                    let account_id = account_id.clone();
                                                    spawn(async move {
                                                        loading_provider_diagnostics.set(true);
                                                        error.set(None);
                                                        notice.set(None);
                                                        match use_mail::diagnostics(&account_id).await {
                                                            Ok(result) => provider_diagnostics.set(Some(result)),
                                                            Err(e) => error.set(Some(e)),
                                                        }
                                                        loading_provider_diagnostics.set(false);
                                                    });
                                                }
                                            },
                                            if loading_provider_diagnostics() {
                                                span { class: "loading loading-spinner loading-xs" }
                                            } else {
                                                IconRefreshCw { class: "h-4 w-4".to_string() }
                                            }
                                            span { "Run diagnostics" }
                                        }
                                    }

                                    if loading_provider_diagnostics() && diagnostics_for_account.is_none() {
                                        div { class: "mt-3 rounded border border-base-300 px-3 py-4 text-sm text-base-content/60",
                                            span { class: "loading loading-spinner loading-xs mr-2" }
                                            "Checking provider settings"
                                        }
                                    }

                                    if let Some(diagnostics) = diagnostics_for_account.as_ref() {
                                        {
                                            let imap_capabilities = diagnostics
                                                .imap
                                                .capabilities
                                                .iter()
                                                .take(12)
                                                .cloned()
                                                .collect::<Vec<_>>();
                                            let smtp_capabilities = diagnostics
                                                .smtp
                                                .capabilities
                                                .iter()
                                                .take(12)
                                                .cloned()
                                                .collect::<Vec<_>>();
                                            let role_rows = diagnostics.roles.clone();
                                            let folder_rows = diagnostics.folders.clone();
                                            let recent_errors = diagnostics.recent_errors.clone();
                                            rsx! {
                                                div { class: "mt-3 grid gap-3 md:grid-cols-2",
                                                    div { class: "rounded border border-base-300 bg-base-100 p-3",
                                                        div { class: "flex items-center justify-between gap-3",
                                                            div { class: "text-sm font-medium", "IMAP" }
                                                            span { class: "{provider_status_badge_class(diagnostics.imap.ok)}",
                                                                "{provider_status_label(diagnostics.imap.ok)}"
                                                            }
                                                        }
                                                        div { class: "mt-1 truncate text-xs text-base-content/60",
                                                            "{diagnostics.imap.username}@{diagnostics.imap.host}:{diagnostics.imap.port} ({security_label(diagnostics.imap.security)})"
                                                        }
                                                        if let Some(message) = diagnostics.imap.error.as_ref() {
                                                            div { class: "mt-2 whitespace-pre-wrap break-words text-xs text-error", "{message}" }
                                                        }
                                                        if !imap_capabilities.is_empty() {
                                                            div { class: "mt-2 flex flex-wrap gap-1",
                                                                for capability in imap_capabilities {
                                                                    span { class: "badge badge-ghost badge-sm", "{capability}" }
                                                                }
                                                                if diagnostics.imap.capabilities.len() > 12 {
                                                                    span { class: "badge badge-ghost badge-sm",
                                                                        "+{diagnostics.imap.capabilities.len() - 12}"
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }

                                                    div { class: "rounded border border-base-300 bg-base-100 p-3",
                                                        div { class: "flex items-center justify-between gap-3",
                                                            div { class: "text-sm font-medium", "SMTP" }
                                                            span { class: "{provider_status_badge_class(diagnostics.smtp.ok)}",
                                                                "{provider_status_label(diagnostics.smtp.ok)}"
                                                            }
                                                        }
                                                        div { class: "mt-1 truncate text-xs text-base-content/60",
                                                            "{diagnostics.smtp.username}@{diagnostics.smtp.host}:{diagnostics.smtp.port} ({security_label(diagnostics.smtp.security)})"
                                                        }
                                                        if let Some(message) = diagnostics.smtp.error.as_ref() {
                                                            div { class: "mt-2 whitespace-pre-wrap break-words text-xs text-error", "{message}" }
                                                        }
                                                        if !smtp_capabilities.is_empty() {
                                                            div { class: "mt-2 flex flex-wrap gap-1",
                                                                for capability in smtp_capabilities {
                                                                    span { class: "badge badge-ghost badge-sm", "{capability}" }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }

                                                div { class: "mt-3 rounded border border-base-300 bg-base-100 p-3",
                                                    div { class: "flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between",
                                                        div {
                                                            div { class: "text-sm font-medium", "Sent copy" }
                                                            div { class: "mt-1 text-xs text-base-content/60",
                                                                "{diagnostics.sent_copy.detail}"
                                                            }
                                                        }
                                                        span { class: "{sent_copy_diagnostics_badge_class(diagnostics.sent_copy.status)}",
                                                            "{sent_copy_diagnostics_label(diagnostics.sent_copy.status)}"
                                                        }
                                                    }
                                                    if let Some(path) = diagnostics.sent_copy.sent_folder_path.as_ref() {
                                                        div { class: "mt-2 truncate text-xs text-base-content/60", "Folder: {path}" }
                                                    }
                                                }

                                                div { class: "mt-3 rounded border border-base-300 bg-base-100 p-3",
                                                    div { class: "text-sm font-medium", "Folder roles" }
                                                    div { class: "mt-2 flex flex-wrap gap-1.5",
                                                        for row in role_rows {
                                                            span { class: "{role_diagnostics_badge_class(row.status)}",
                                                                if let Some(path) = row.folder_path.as_ref() {
                                                                    "{folder_role_name(row.role)}: {path}"
                                                                } else {
                                                                    "{folder_role_name(row.role)}: missing"
                                                                }
                                                            }
                                                        }
                                                    }
                                                    details { class: "mt-3",
                                                        summary { class: "cursor-pointer text-xs font-medium text-base-content/70",
                                                            "Folder inference ({folder_rows.len()} cached)"
                                                        }
                                                        div { class: "mt-2 max-h-44 overflow-auto rounded border border-base-300",
                                                            for folder in folder_rows {
                                                                div { class: "grid grid-cols-[minmax(0,1fr)_auto] gap-2 border-b border-base-300 px-2 py-1.5 text-xs last:border-b-0",
                                                                    div { class: "min-w-0",
                                                                        div { class: "truncate", "{folder.path}" }
                                                                        if !folder.attributes.is_empty() {
                                                                            div { class: "truncate text-base-content/50", "{folder.attributes.join(\", \")}" }
                                                                        }
                                                                    }
                                                                    div { class: "text-right text-base-content/60",
                                                                        if let Some(role) = folder.role {
                                                                            "{folder_role_name(role)}"
                                                                        } else {
                                                                            "None"
                                                                        }
                                                                        span { " / {folder_role_source_label(folder.role_source)}" }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }

                                                div { class: "mt-3 rounded border border-base-300 bg-base-100 p-3",
                                                    div { class: "text-sm font-medium", "Recent provider errors" }
                                                    if recent_errors.is_empty() {
                                                        div { class: "mt-2 text-xs text-base-content/60", "No recent provider errors are recorded." }
                                                    } else {
                                                        div { class: "mt-2 grid gap-2",
                                                            for item in recent_errors {
                                                                div { class: "rounded bg-base-200/60 px-2 py-1.5 text-xs",
                                                                    div { class: "flex flex-wrap items-center gap-2 text-base-content/60",
                                                                        span { class: "font-medium text-base-content/80", "{item.scope}" }
                                                                        span { "{item.operation}" }
                                                                        if let Some(at) = item.at.as_ref() {
                                                                            span { "{local_time::date_time(at)}" }
                                                                        }
                                                                        if let Some(path) = item.folder_path.as_ref() {
                                                                            span { class: "truncate", "{path}" }
                                                                        }
                                                                    }
                                                                    div { class: "mt-1 whitespace-pre-wrap break-words text-error", "{item.message}" }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }

                                                div { class: "mt-2 text-xs text-base-content/50",
                                                    "Generated {local_time::date_time(&diagnostics.generated_at)}"
                                                    if diagnostics.sync_in_progress {
                                                        span { " while sync is in progress" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                div { class: "mt-6 border-t border-base-300 pt-5",
                                    div { class: "flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between",
                                        div {
                                            div { class: "text-sm font-semibold", "Sender identities" }
                                            div { class: "mt-1 text-xs text-base-content/60",
                                                "Each identity can use a different From address, Reply-To, and signature."
                                            }
                                        }
                                        button {
                                            class: "btn btn-sm btn-outline gap-2",
                                            disabled: saving_identity(),
                                            onclick: {
                                                let account = account.clone();
                                                let account_identities = account_identities.clone();
                                                move |_| {
                                                    identity_editing_id.set(String::new());
                                                    identity_display_name.set(account.display_name.clone());
                                                    identity_email_address.set(account.email_address.clone());
                                                    identity_reply_to.set(String::new());
                                                    identity_signature.set(String::new());
                                                    identity_is_default.set(account_identities.is_empty());
                                                    identity_editor_open.set(true);
                                                }
                                            },
                                            IconPlus { class: "h-4 w-4".to_string() }
                                            span { "Add identity" }
                                        }
                                    }

                                    div { class: "mt-3 grid gap-2",
                                        if account_identities.is_empty() {
                                            div { class: "rounded border border-dashed border-base-300 px-3 py-4 text-sm text-base-content/60",
                                                "No sender identities yet. The account address will be used until one is added."
                                            }
                                        }
                                        for identity in account_identities.clone() {
                                            {
                                                let identity_id = identity.id.clone();
                                                let identity_for_edit = identity.clone();
                                                let deleting_this_identity = deleting_identity_id() == identity_id;
                                                rsx! {
                                                    div {
                                                        key: "{identity_id}",
                                                        class: "flex flex-col gap-3 rounded border border-base-300 bg-base-100 px-3 py-2 sm:flex-row sm:items-center sm:justify-between",
                                                        div { class: "min-w-0",
                                                            div { class: "flex min-w-0 flex-wrap items-center gap-2",
                                                                span { class: "truncate text-sm font-medium", "{identity_label(&identity)}" }
                                                                if identity.is_default {
                                                                    span { class: "badge badge-primary badge-sm", "Default" }
                                                                }
                                                            }
                                                            if let Some(reply_to) = identity.reply_to.as_ref().filter(|value| !value.trim().is_empty()) {
                                                                div { class: "mt-1 truncate text-xs text-base-content/60", "Reply-To: {reply_to}" }
                                                            }
                                                            if identity.signature.as_ref().is_some_and(|value| !value.trim().is_empty()) {
                                                                div { class: "mt-1 text-xs text-base-content/50", "Signature configured" }
                                                            }
                                                        }
                                                        div { class: "flex shrink-0 items-center gap-1",
                                                            if !identity.is_default {
                                                                button {
                                                                    class: "btn btn-ghost btn-xs",
                                                                    disabled: saving_identity() || deleting_this_identity,
                                                                    onclick: {
                                                                        let identity_id = identity_id.clone();
                                                                        move |_| {
                                                                            let identity_id = identity_id.clone();
                                                                            spawn(async move {
                                                                                saving_identity.set(true);
                                                                                error.set(None);
                                                                                notice.set(None);
                                                                                let req = UpdateMailIdentityRequest {
                                                                                    display_name: None,
                                                                                    email_address: None,
                                                                                    reply_to: None,
                                                                                    signature: None,
                                                                                    is_default: Some(true),
                                                                                };
                                                                                match use_mail::update_identity(&identity_id, &req).await {
                                                                                    Ok(_) => {
                                                                                        match use_mail::list_identities().await {
                                                                                            Ok(rows) => identities.set(rows),
                                                                                            Err(e) => error.set(Some(e)),
                                                                                        }
                                                                                    }
                                                                                    Err(e) => error.set(Some(e)),
                                                                                }
                                                                                saving_identity.set(false);
                                                                            });
                                                                        }
                                                                    },
                                                                    "Make default"
                                                                }
                                                            }
                                                            button {
                                                                class: "btn btn-ghost btn-xs h-8 min-h-8 w-8 p-0",
                                                                title: "Edit identity",
                                                                disabled: saving_identity() || deleting_this_identity,
                                                                onclick: move |_| {
                                                                    identity_editing_id.set(identity_for_edit.id.clone());
                                                                    identity_display_name.set(identity_for_edit.display_name.clone());
                                                                    identity_email_address.set(identity_for_edit.email_address.clone());
                                                                    identity_reply_to.set(identity_for_edit.reply_to.clone().unwrap_or_default());
                                                                    identity_signature.set(identity_for_edit.signature.clone().unwrap_or_default());
                                                                    identity_is_default.set(identity_for_edit.is_default);
                                                                    identity_editor_open.set(true);
                                                                },
                                                                IconPencil { class: "h-4 w-4".to_string() }
                                                            }
                                                            button {
                                                                class: "btn btn-ghost btn-xs h-8 min-h-8 w-8 p-0 text-error",
                                                                title: "Delete identity",
                                                                disabled: saving_identity() || deleting_this_identity,
                                                                onclick: {
                                                            let identity = identity.clone();
                                                            move |_| deleting_identity.set(Some(identity.clone()))
                                                        },
                                                                if deleting_this_identity {
                                                                    span { class: "loading loading-spinner loading-xs" }
                                                                } else {
                                                                    IconTrash { class: "h-4 w-4".to_string() }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    if identity_editor_open() {
                                        div { class: "mt-4 rounded border border-base-300 bg-base-200/30 p-3",
                                            div { class: "text-sm font-semibold",
                                                if identity_editing_id().is_empty() {
                                                    "New identity"
                                                } else {
                                                    "Edit identity"
                                                }
                                            }
                                            div { class: "mt-3 grid gap-3 md:grid-cols-2",
                                                label { class: "form-control",
                                                    span { class: "label-text", "Display name" }
                                                    input {
                                                        class: "input input-bordered",
                                                        value: "{identity_display_name()}",
                                                        oninput: move |e| identity_display_name.set(e.value()),
                                                    }
                                                }
                                                label { class: "form-control",
                                                    span { class: "label-text", "Email address" }
                                                    input {
                                                        class: "input input-bordered",
                                                        r#type: "email",
                                                        value: "{identity_email_address()}",
                                                        oninput: move |e| identity_email_address.set(e.value()),
                                                    }
                                                }
                                                label { class: "form-control md:col-span-2",
                                                    span { class: "label-text", "Reply-To" }
                                                    input {
                                                        class: "input input-bordered",
                                                        r#type: "email",
                                                        value: "{identity_reply_to()}",
                                                        placeholder: "Optional",
                                                        oninput: move |e| identity_reply_to.set(e.value()),
                                                    }
                                                }
                                                label { class: "form-control md:col-span-2",
                                                    span { class: "label-text", "Signature" }
                                                    textarea {
                                                        class: "textarea textarea-bordered",
                                                        rows: 3,
                                                        value: "{identity_signature()}",
                                                        placeholder: "Optional",
                                                        oninput: move |e| identity_signature.set(e.value()),
                                                    }
                                                }
                                                label { class: "label cursor-pointer justify-start gap-3 rounded border border-base-300 px-3 md:col-span-2",
                                                    input {
                                                        class: "toggle toggle-sm",
                                                        r#type: "checkbox",
                                                        checked: identity_is_default(),
                                                        onchange: move |e| identity_is_default.set(e.checked()),
                                                    }
                                                    span {
                                                        span { class: "block text-sm font-medium", "Use as default sender" }
                                                        span { class: "block text-xs text-base-content/60", "Compose uses this identity when no specific sender is selected." }
                                                    }
                                                }
                                            }
                                            div { class: "mt-3 flex justify-end gap-2",
                                                button {
                                                    class: "btn btn-sm",
                                                    disabled: saving_identity(),
                                                    onclick: move |_| {
                                                        identity_editor_open.set(false);
                                                        identity_editing_id.set(String::new());
                                                    },
                                                    "Cancel"
                                                }
                                                button {
                                                    class: "btn btn-sm btn-primary",
                                                    disabled: saving_identity(),
                                                    onclick: {
                                                        let account_id = account_id.clone();
                                                        move |_| {
                                                            let account_id = account_id.clone();
                                                            let editing_id = identity_editing_id();
                                                            let display = identity_display_name();
                                                            let email = identity_email_address();
                                                            let reply_to = non_empty(&identity_reply_to());
                                                            let signature = non_empty(&identity_signature());
                                                            let is_default = identity_is_default();
                                                            spawn(async move {
                                                                saving_identity.set(true);
                                                                error.set(None);
                                                                notice.set(None);
                                                                let result = if editing_id.trim().is_empty() {
                                                                    let req = CreateMailIdentityRequest {
                                                                        account_id,
                                                                        display_name: display,
                                                                        email_address: email,
                                                                        reply_to,
                                                                        signature,
                                                                        is_default,
                                                                    };
                                                                    use_mail::create_identity(&req).await
                                                                } else {
                                                                    let req = UpdateMailIdentityRequest {
                                                                        display_name: Some(display),
                                                                        email_address: Some(email),
                                                                        reply_to: Some(Some(reply_to.unwrap_or_default())),
                                                                        signature: Some(Some(signature.unwrap_or_default())),
                                                                        is_default: if is_default { Some(true) } else { None },
                                                                    };
                                                                    use_mail::update_identity(&editing_id, &req).await
                                                                };
                                                                match result {
                                                                    Ok(_) => {
                                                                        match use_mail::list_identities().await {
                                                                            Ok(rows) => {
                                                                                identities.set(rows);
                                                                            }
                                                                            Err(e) => error.set(Some(e)),
                                                                        }
                                                                        identity_editor_open.set(false);
                                                                        identity_editing_id.set(String::new());
                                                                        notice.set(Some("Identity saved".to_string()));
                                                                    }
                                                                    Err(e) => error.set(Some(e)),
                                                                }
                                                                saving_identity.set(false);
                                                            });
                                                        }
                                                    },
                                                    if saving_identity() {
                                                        span { class: "loading loading-spinner loading-xs" }
                                                    }
                                                    "Save identity"
                                                }
                                            }
                                        }
                                    }
                                }

                                div { class: "modal-action items-center justify-between",
                                    button {
                                        class: if confirming_account_delete() {
                                            "btn btn-error gap-2"
                                        } else {
                                            "btn btn-outline btn-error gap-2"
                                        },
                                        disabled: saving_account_settings() || deleting_account(),
                                        onclick: {
                                            let account_id = account_id.clone();
                                            move |_| {
                                                if !confirming_account_delete() {
                                                    confirming_account_delete.set(true);
                                                    return;
                                                }
                                                let account_id = account_id.clone();
                                                spawn(async move {
                                                    deleting_account.set(true);
                                                    error.set(None);
                                                    notice.set(None);
                                                    match use_mail::delete_account(&account_id).await {
                                                        Ok(_) => {
                                                            match use_mail::list_accounts().await {
                                                        Ok(list) => {
                                                            let next = list.first().map(|a| a.id.clone()).unwrap_or_default();
                                                            compose.set(None);
                                                            accounts.set(list);
                                                            view.select_account(&next);
                                                            account_settings.set(None);
                                                            notice.set(Some("Mail account deleted".to_string()));
                                                            nav.replace(if next.is_empty() {
                                                                Route::Mail {}
                                                            } else {
                                                                Route::MailAccount { account_id: next }
                                                            });
                                                            if let Ok(rows) = use_mail::list_identities().await {
                                                                identities.set(rows);
                                                            }
                                                            let tick = account_dirty.peek().0 + 1;
                                                            account_dirty.set(MailAccountDirtyTick(tick));
                                                        }
                                                        Err(e) => error.set(Some(e)),
                                                    }
                                                        }
                                                        Err(e) => error.set(Some(e)),
                                                    }
                                                    deleting_account.set(false);
                                                    confirming_account_delete.set(false);
                                                });
                                            }
                                        },
                                        if deleting_account() {
                                            span { class: "loading loading-spinner loading-xs" }
                                        } else {
                                            IconTrash { class: "h-4 w-4".to_string() }
                                        }
                                        if confirming_account_delete() {
                                            span { "Confirm delete" }
                                        } else {
                                            span { "Delete" }
                                        }
                                    }
                                    div { class: "flex gap-2",
                                        button {
                                            class: "btn",
                                            disabled: saving_account_settings() || deleting_account(),
                                            onclick: move |_| account_settings.set(None),
                                            "Cancel"
                                        }
                                        button {
                                            class: "btn btn-primary",
                                            disabled: saving_account_settings() || deleting_account(),
                                            onclick: {
                                                let account_id = account_id.clone();
                                                move |_| {
                                                    let account_id = account_id.clone();
                                                    let display = account_display_name();
                                                    let email = account_email_address();
                                                    let imap_host_val = account_imap_host();
                                                    let imap_user = account_imap_username();
                                                    let smtp_host_val = account_smtp_host();
                                                    let smtp_user = account_smtp_username();
                                                    let ports = parse_port(&account_imap_port(), "IMAP")
                                                        .and_then(|imap| Ok((imap, parse_port(&account_smtp_port(), "SMTP")?)));
                                                    let (imap_port_val, smtp_port_val) = match ports {
                                                        Ok(ports) => ports,
                                                        Err(e) => {
                                                            error.set(Some(e));
                                                            return;
                                                        }
                                                    };
                                                    let imap_sec = security_from_value(&account_imap_security());
                                                    let smtp_sec = security_from_value(&account_smtp_security());
                                                    let pass = account_password();
                                                    let sync_enabled = account_sync_enabled();
                                                    let Ok(sort_order) = account_sort_order().trim().parse::<i32>() else {
                                                        error.set(Some("The sort order must be a whole number.".to_string()));
                                                        return;
                                                    };
                                                    let sync_interval_secs = match sync_interval_secs_from_minutes(
                                                        &account_sync_interval_minutes(),
                                                    ) {
                                                        Ok(value) => value,
                                                        Err(e) => {
                                                            error.set(Some(e));
                                                            return;
                                                        }
                                                    };
                                                    spawn(async move {
                                                        saving_account_settings.set(true);
                                                        error.set(None);
                                                        notice.set(None);
                                                        let req = UpdateMailAccountRequest {
                                                            display_name: Some(display),
                                                            email_address: Some(email),
                                                            imap: Some(MailServerSettings {
                                                                host: imap_host_val,
                                                                port: imap_port_val,
                                                                security: imap_sec,
                                                                username: imap_user,
                                                            }),
                                                            smtp: Some(MailServerSettings {
                                                                host: smtp_host_val,
                                                                port: smtp_port_val,
                                                                security: smtp_sec,
                                                                username: smtp_user,
                                                            }),
                                                            sort_order: Some(sort_order),
                                                            sync_enabled: Some(sync_enabled),
                                                            sync_interval_secs: Some(Some(sync_interval_secs.unwrap_or(0))),
                                                        };
                                                        match use_mail::update_account(&account_id, &req).await {
                                                            Ok(updated) => {
                                                                if !pass.trim().is_empty() {
                                                                    if let Err(e) = use_mail::set_credential(&account_id, &pass).await {
                                                                        error.set(Some(e));
                                                                        saving_account_settings.set(false);
                                                                        return;
                                                                    }
                                                                }
                                                                let mut current = accounts();
                                                                for item in &mut current {
                                                                    if item.id == updated.id {
                                                                        *item = updated.clone();
                                                                        break;
                                                                    }
                                                                }
                                                                current.sort_by(|a, b| {
                                                                    a.sort_order
                                                                        .cmp(&b.sort_order)
                                                                        .then_with(|| a.email_address.cmp(&b.email_address))
                                                                });
                                                                accounts.set(current);
                                                                let next = account_dirty.peek().0 + 1;
                                                                account_dirty.set(MailAccountDirtyTick(next));
                                                                account_settings.set(None);
                                                                notice.set(Some("Account settings saved".to_string()));
                                                            }
                                                            Err(e) => error.set(Some(e)),
                                                        }
                                                        saving_account_settings.set(false);
                                                    });
                                                }
                                            },
                                            if saving_account_settings() {
                                                span { class: "loading loading-spinner loading-xs" }
                                            }
                                            "Save"
                                        }
                                    }
                                }
                            }
                            div { class: "modal-backdrop" }
                        }
                    }
                }
            }

            if let Some(folder) = settings_folder() {
                {
                    let auto_label = match folder.role {
                        Some(role) => format!("Automatic ({})", folder_role_name(role)),
                        None => "Automatic".to_string(),
                    };
                    rsx! {
                        div { class: "modal modal-open",
                            div { class: "modal-box max-w-xl",
                                h2 { class: "text-xl font-semibold", "Folder settings" }
                                div { class: "mt-1 truncate text-sm text-base-content/60", "{folder.display_path}" }

                                div { class: "mt-5 grid gap-4",
                                    label { class: "form-control",
                                        span { class: "label-text", "Folder role" }
                                        select {
                                            class: "select select-bordered",
                                            onchange: move |e| folder_role_value.set(e.value()),
                                            option { value: "auto", selected: folder_role_value() == "auto", "{auto_label}" }
                                            option { value: "none", selected: folder_role_value() == "none", "None" }
                                            option { value: "inbox", selected: folder_role_value() == "inbox", "Inbox" }
                                            option { value: "sent", selected: folder_role_value() == "sent", "Sent" }
                                            option { value: "drafts", selected: folder_role_value() == "drafts", "Drafts" }
                                            option { value: "archive", selected: folder_role_value() == "archive", "Archive" }
                                            option { value: "trash", selected: folder_role_value() == "trash", "Trash" }
                                            option { value: "spam", selected: folder_role_value() == "spam", "Spam" }
                                            option { value: "all_mail", selected: folder_role_value() == "all_mail", "All mail" }
                                        }
                                    }
                                    label { class: "label cursor-pointer justify-start gap-3 rounded border border-base-300 px-3",
                                        input {
                                            class: "toggle toggle-sm",
                                            r#type: "checkbox",
                                            checked: folder_sync_enabled(),
                                            onchange: move |e| folder_sync_enabled.set(e.checked()),
                                        }
                                        span {
                                            span { class: "block text-sm font-medium", "Include in account sync" }
                                            span { class: "block text-xs text-base-content/60", "Manual folder sync remains available." }
                                        }
                                    }
                                }

                                div { class: "modal-action",
                                    button {
                                        class: "btn",
                                        disabled: saving_folder_settings(),
                                        onclick: move |_| settings_folder.set(None),
                                        "Cancel"
                                    }
                                    button {
                                        class: "btn btn-primary",
                                        disabled: saving_folder_settings(),
                                        onclick: move |_| {
                                            let folder = folder.clone();
                                            let role_value = folder_role_value();
                                            let sync_enabled = folder_sync_enabled();
                                            spawn(async move {
                                                saving_folder_settings.set(true);
                                                error.set(None);
                                                notice.set(None);
                                                let req = UpdateMailFolderRequest {
                                                    role: if role_value == "auto" {
                                                        None
                                                    } else {
                                                        folder_role_from_value(&role_value)
                                                    },
                                                    infer_role: role_value == "auto",
                                                    clear_role: role_value == "none",
                                                    sync_enabled: Some(sync_enabled),
                                                };
                                                match use_mail::update_folder(&folder.account_id, &folder.id, &req).await {
                                                    Ok(updated) => {
                                                        let mut current = folders();
                                                        for item in &mut current {
                                                            if item.id == updated.id {
                                                                *item = updated.clone();
                                                                break;
                                                            }
                                                        }
                                                        folders.set(current);
                                                        settings_folder.set(None);
                                                        notice.set(Some("Folder settings saved".to_string()));
                                                    }
                                                    Err(e) => error.set(Some(e)),
                                                }
                                                saving_folder_settings.set(false);
                                            });
                                        },
                                        if saving_folder_settings() {
                                            span { class: "loading loading-spinner loading-xs" }
                                        }
                                        "Save"
                                    }
                                }
                            }
                            div { class: "modal-backdrop" }
                        }
                    }
                }
            }

            if let Some(draft) = deleting_draft() {
                ConfirmDialog {
                    title: "Delete this draft?",
                    text: format!("“{}” and its attachments are deleted for good.", draft_subject_label(&draft)),
                    confirm: "Delete",
                    on_confirm: move |_| delete_draft(draft.id.clone()),
                    on_close: move |_| deleting_draft.set(None),
                }
            }
            if let Some(identity) = deleting_identity() {
                ConfirmDialog {
                    title: "Delete this identity?",
                    text: format!("{} and its signature are deleted.", identity_label(&identity)),
                    confirm: "Delete",
                    on_confirm: move |_| delete_identity(identity.id.clone()),
                    on_close: move |_| deleting_identity.set(None),
                }
            }

            if error().is_some() || notice().is_some() {
                div {
                    class: "pointer-events-none fixed right-4 z-[1100] flex w-[min(28rem,calc(100vw-2rem))] flex-col gap-2",
                    style: "bottom: calc({toast_offset} + env(safe-area-inset-bottom))",
                    if let Some(e) = error() {
                        div { class: "pointer-events-auto rounded-xl bg-error p-3 text-sm text-error-content shadow-xl",
                            div { class: "flex items-start gap-3",
                                div { class: "min-w-0 flex-1",
                                    div { class: "font-medium", "Error" }
                                    div { class: "mt-1 whitespace-pre-wrap break-words", "{e}" }
                                }
                                button {
                                    class: "btn btn-ghost btn-xs h-7 min-h-7 w-7 shrink-0 p-0 text-error-content",
                                    title: "Close",
                                    onclick: move |_| error.set(None),
                                    IconX { class: "h-4 w-4".to_string() }
                                }
                            }
                        }
                    }
                    if let Some(message) = notice() {
                        div { class: "pointer-events-auto rounded-xl bg-info p-3 text-sm text-info-content shadow-xl",
                            div { class: "flex items-start gap-3",
                                div { class: "min-w-0 flex-1",
                                    div { class: "font-medium", "Notice" }
                                    div { class: "mt-1 whitespace-pre-wrap break-words", "{message}" }
                                }
                                button {
                                    class: "btn btn-ghost btn-xs h-7 min-h-7 w-7 shrink-0 p-0 text-info-content",
                                    title: "Close",
                                    onclick: move |_| notice.set(None),
                                    IconX { class: "h-4 w-4".to_string() }
                                }
                            }
                        }
                    }
                }
            }

            if let Some(message) = sync_status_message {
                div { class: "pointer-events-none fixed inset-x-0 bottom-0 z-50",
                    div {
                        class: "pointer-events-auto flex w-full min-w-0 items-center gap-2 border-y border-info/30 bg-base-100/95 px-4 py-2 text-sm text-info shadow-lg backdrop-blur",
                        style: "padding-bottom: calc(0.5rem + env(safe-area-inset-bottom))",
                        span { class: "loading loading-spinner loading-xs" }
                        span { class: "truncate", "{message}" }
                    }
                }
            }
        }
    }
}

#[component]
fn MailMessageHtmlBody(
    body: String,
    message_id: String,
    mut remote_images_loaded_messages: Signal<Vec<String>>,
) -> Element {
    let has_remote_images = body.contains("data-uc-remote-src=");
    let remote_images_loaded = remote_images_loaded_messages.read().contains(&message_id);
    let display_body = message_html(&body, remote_images_loaded).unwrap_or_else(|| body.clone());

    rsx! {
        if has_remote_images && !remote_images_loaded {
            div { class: "mb-4 flex flex-col gap-2 border border-base-300 bg-base-100 p-3 text-sm sm:flex-row sm:items-center sm:justify-between",
                div { class: "text-base-content/70", "Remote images are blocked for this message." }
                button {
                    class: "btn btn-xs btn-outline gap-2 self-start sm:self-auto",
                    onclick: move |_| {
                        let mut loaded = remote_images_loaded_messages();
                        if !loaded.iter().any(|id| id == &message_id) {
                            loaded.push(message_id.clone());
                        }
                        remote_images_loaded_messages.set(loaded);
                    },
                    IconEye { class: "h-4 w-4".to_string() }
                    span { "Load images" }
                }
            }
        }
        div {
            class: "max-w-none break-words text-sm leading-6 [&_a]:text-primary [&_blockquote]:border-l-2 [&_blockquote]:border-base-300 [&_blockquote]:pl-3 [&_blockquote]:text-base-content/70 [&_img]:max-w-full [&_table]:max-w-full",
            dangerous_inner_html: "{display_body}",
        }
    }
}

fn security_from_value(value: &str) -> MailSecurity {
    match value {
        "start_tls" => MailSecurity::StartTls,
        "plain" => MailSecurity::Plain,
        _ => MailSecurity::Tls,
    }
}

fn security_to_value(value: MailSecurity) -> &'static str {
    match value {
        MailSecurity::StartTls => "start_tls",
        MailSecurity::Plain => "plain",
        MailSecurity::Tls => "tls",
    }
}

fn security_label(value: MailSecurity) -> &'static str {
    match value {
        MailSecurity::StartTls => "STARTTLS",
        MailSecurity::Plain => "Plain",
        MailSecurity::Tls => "TLS",
    }
}

fn provider_status_badge_class(ok: Option<bool>) -> &'static str {
    match ok {
        Some(true) => "badge badge-success badge-sm",
        Some(false) => "badge badge-error badge-sm",
        None => "badge badge-ghost badge-sm",
    }
}

fn provider_status_label(ok: Option<bool>) -> &'static str {
    match ok {
        Some(true) => "Connected",
        Some(false) => "Failed",
        None => "Not checked",
    }
}

fn role_diagnostics_badge_class(status: MailProviderRoleStatus) -> &'static str {
    match status {
        MailProviderRoleStatus::Found => "badge badge-outline badge-sm",
        MailProviderRoleStatus::Missing => "badge badge-warning badge-sm",
    }
}

fn sent_copy_diagnostics_badge_class(status: MailSentCopyDiagnosticStatus) -> &'static str {
    match status {
        MailSentCopyDiagnosticStatus::Ready => "badge badge-success badge-sm",
        MailSentCopyDiagnosticStatus::MissingSentFolder => "badge badge-warning badge-sm",
    }
}

fn sent_copy_diagnostics_label(status: MailSentCopyDiagnosticStatus) -> &'static str {
    match status {
        MailSentCopyDiagnosticStatus::Ready => "Ready",
        MailSentCopyDiagnosticStatus::MissingSentFolder => "No Sent folder",
    }
}

fn folder_role_source_label(source: MailFolderRoleSource) -> &'static str {
    match source {
        MailFolderRoleSource::Inferred => "auto",
        MailFolderRoleSource::User => "manual",
    }
}

fn sorted_mail_folders(folders: &[MailFolderResponse]) -> Vec<MailFolderResponse> {
    let folder_paths = folders
        .iter()
        .map(|folder| folder.path.as_str())
        .collect::<std::collections::HashSet<_>>();
    let mut by_parent = std::collections::HashMap::<Option<String>, Vec<MailFolderResponse>>::new();
    for folder in folders {
        let parent = folder
            .parent_path
            .as_ref()
            .filter(|path| folder_paths.contains(path.as_str()))
            .cloned();
        by_parent.entry(parent).or_default().push(folder.clone());
    }
    for children in by_parent.values_mut() {
        sort_mail_folder_siblings(children);
    }

    let mut out = Vec::with_capacity(folders.len());
    append_mail_folder_children(None, &mut by_parent, &mut out);
    while !by_parent.is_empty() {
        let next_parent = by_parent.keys().next().cloned().unwrap_or(None);
        append_mail_folder_children(next_parent.as_deref(), &mut by_parent, &mut out);
    }
    out
}

fn append_mail_folder_children(
    parent: Option<&str>,
    by_parent: &mut std::collections::HashMap<Option<String>, Vec<MailFolderResponse>>,
    out: &mut Vec<MailFolderResponse>,
) {
    let key = parent.map(str::to_string);
    let Some(children) = by_parent.remove(&key) else {
        return;
    };
    for child in children {
        let path = child.path.clone();
        out.push(child);
        append_mail_folder_children(Some(&path), by_parent, out);
    }
}

fn sort_mail_folder_siblings(folders: &mut [MailFolderResponse]) {
    folders.sort_by(|a, b| {
        folder_role_rank(a.role)
            .cmp(&folder_role_rank(b.role))
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
            .then_with(|| {
                a.path
                    .to_ascii_lowercase()
                    .cmp(&b.path.to_ascii_lowercase())
            })
    });
}

fn folder_role_rank(role: Option<MailFolderRole>) -> u8 {
    match role {
        Some(MailFolderRole::Inbox) => 0,
        Some(MailFolderRole::Sent) => 10,
        Some(MailFolderRole::Drafts) => 20,
        Some(MailFolderRole::Archive) => 30,
        Some(MailFolderRole::Spam) => 40,
        Some(MailFolderRole::Trash) => 50,
        Some(MailFolderRole::AllMail) => 60,
        None => 100,
    }
}

fn folder_role_label(role: Option<MailFolderRole>) -> Option<&'static str> {
    role.map(folder_role_name)
}

fn folder_role_name(role: MailFolderRole) -> &'static str {
    match role {
        MailFolderRole::Inbox => "Inbox",
        MailFolderRole::Sent => "Sent",
        MailFolderRole::Drafts => "Drafts",
        MailFolderRole::Trash => "Trash",
        MailFolderRole::Archive => "Archive",
        MailFolderRole::Spam => "Spam",
        MailFolderRole::AllMail => "All mail",
    }
}

fn folder_role_value_for(folder: &MailFolderResponse) -> String {
    if folder.role_source == MailFolderRoleSource::Inferred {
        return "auto".to_string();
    }
    match folder.role {
        Some(MailFolderRole::Inbox) => "inbox",
        Some(MailFolderRole::Sent) => "sent",
        Some(MailFolderRole::Drafts) => "drafts",
        Some(MailFolderRole::Trash) => "trash",
        Some(MailFolderRole::Archive) => "archive",
        Some(MailFolderRole::Spam) => "spam",
        Some(MailFolderRole::AllMail) => "all_mail",
        None => "none",
    }
    .to_string()
}

fn folder_role_from_value(value: &str) -> Option<MailFolderRole> {
    match value {
        "inbox" => Some(MailFolderRole::Inbox),
        "sent" => Some(MailFolderRole::Sent),
        "drafts" => Some(MailFolderRole::Drafts),
        "trash" => Some(MailFolderRole::Trash),
        "archive" => Some(MailFolderRole::Archive),
        "spam" => Some(MailFolderRole::Spam),
        "all_mail" => Some(MailFolderRole::AllMail),
        _ => None,
    }
}

fn folder_depth(folder: &MailFolderResponse) -> usize {
    folder
        .delimiter
        .as_deref()
        .filter(|d| !d.is_empty())
        .map(|delimiter| folder.path.matches(delimiter).count())
        .unwrap_or(0)
}

fn sync_interval_minutes_value(seconds: u64) -> String {
    seconds.div_ceil(60).to_string()
}

fn sync_interval_secs_from_minutes(input: &str) -> Result<Option<u64>, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let minutes = trimmed
        .parse::<u64>()
        .map_err(|_| "Sync interval must be a whole number of minutes".to_string())?;
    if !(MAIL_MIN_SYNC_INTERVAL_MINUTES..=MAIL_MAX_SYNC_INTERVAL_MINUTES).contains(&minutes) {
        return Err(format!(
            "Sync interval must be between {} minute and {} minutes",
            MAIL_MIN_SYNC_INTERVAL_MINUTES, MAIL_MAX_SYNC_INTERVAL_MINUTES
        ));
    }
    Ok(Some(minutes * 60))
}

fn account_sync_error_notice(result: &MailAccountSyncResponse) -> Option<String> {
    if result.errors == 0 {
        return None;
    }

    let failed_folders = result
        .folders
        .iter()
        .filter_map(|folder| {
            folder
                .error
                .as_ref()
                .map(|error| format!("{}: {}", folder.folder_path, error))
        })
        .take(3)
        .collect::<Vec<_>>();
    let details = if failed_folders.is_empty() {
        String::new()
    } else {
        format!(" {}", failed_folders.join("; "))
    };
    Some(format!(
        "Account sync finished with {} folder error(s).{}",
        result.errors, details
    ))
}

fn draft_subject_label(draft: &MailDraftResponse) -> String {
    draft
        .subject
        .trim()
        .is_empty()
        .then(|| "(no subject)".to_string())
        .unwrap_or_else(|| draft.subject.clone())
}

fn mail_attachment_name(attachment: &MailAttachmentResponse) -> String {
    attachment
        .filename
        .as_ref()
        .filter(|value| !value.trim().is_empty())
        .cloned()
        .unwrap_or_else(|| "Attachment".to_string())
}

fn mail_attachment_meta(attachment: &MailAttachmentResponse) -> String {
    let mut parts = Vec::new();
    if let Some(size) = attachment.size_bytes {
        parts.push(uncloud_common::validation::format_bytes(size as i64));
    }
    if let Some(content_type) = attachment
        .content_type
        .as_ref()
        .filter(|value| !value.trim().is_empty())
    {
        parts.push(content_type.clone());
    }
    if parts.is_empty() {
        "download".to_string()
    } else {
        parts.join(" | ")
    }
}

fn message_has_flag(message: &MailMessageSummaryResponse, flag: &str) -> bool {
    message.flags.iter().any(|value| {
        value
            .trim()
            .trim_start_matches('\\')
            .eq_ignore_ascii_case(flag.trim_start_matches('\\'))
    })
}

fn mark_message_read(mut message: MailMessageSummaryResponse) -> MailMessageSummaryResponse {
    if !message_has_flag(&message, "\\Seen") {
        message.flags.push("\\Seen".to_string());
    }
    message
}

fn bulk_action_success_label(action: MailMessageMutationAction, count: usize) -> String {
    let noun = if count == 1 { "message" } else { "messages" };
    match action {
        MailMessageMutationAction::MarkRead => format!("Marked {count} {noun} as read"),
        MailMessageMutationAction::MarkUnread => format!("Marked {count} {noun} as unread"),
        MailMessageMutationAction::Archive => format!("Archived {count} {noun}"),
        MailMessageMutationAction::Trash => format!("Moved {count} {noun} to trash"),
        MailMessageMutationAction::Star => format!("Starred {count} {noun}"),
        MailMessageMutationAction::Unstar => format!("Unstarred {count} {noun}"),
        MailMessageMutationAction::Move => format!("Moved {count} {noun}"),
    }
}

/// The server has already removed scripts. This works on parsed HTML, because
/// a search and replace would also change the text of the message.
fn message_html(body: &str, load_remote_images: bool) -> Option<String> {
    let document = web_sys::DomParser::new()
        .ok()?
        .parse_from_string(body, web_sys::SupportedType::TextHtml)
        .ok()?;
    let each = |selector: &str, change: &dyn Fn(web_sys::Element) -> Option<()>| {
        let found = document.query_selector_all(selector).ok()?;
        for i in 0..found.length() {
            if let Some(element) = found.get(i).and_then(|node| node.dyn_into().ok()) {
                let _ = change(element);
            }
        }
        Some(())
    };
    each("a[href]", &|link| {
        link.set_attribute("target", "_blank").ok()?;
        link.set_attribute("rel", "noopener noreferrer").ok()
    })?;
    if load_remote_images {
        each("img[data-uc-remote-src]", &|image| {
            let source = image.get_attribute("data-uc-remote-src")?;
            image.set_attribute("src", &source).ok()
        })?;
    }
    // Pictures inside the message come from the server, which the desktop and
    // Android apps reach at another address and with a token.
    each("img[src^='/api/']", &|image| {
        let source = image.get_attribute("src")?;
        let path = source.strip_prefix("/api")?;
        image
            .set_attribute("src", &api::authenticated_media_url(path))
            .ok()
    })?;
    Some(document.body()?.inner_html())
}

fn message_date(message: &MailMessageSummaryResponse) -> String {
    message
        .internal_date
        .as_deref()
        .or(message.date.as_deref())
        .map(local_time::date_time)
        .unwrap_or_default()
}

fn pane_class(pane: MailMobilePane, active: MailMobilePane) -> &'static str {
    if pane == active {
        "flex uc-mail-pane min-w-0 flex-col border border-base-300 bg-base-100"
    } else {
        "hidden uc-mail-pane min-w-0 flex-col border border-base-300 bg-base-100 lg:flex"
    }
}
