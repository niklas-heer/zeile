//! Pull and merge requests: what the forge worker answers, kept for the Git Workbench's
//! Reviews tab and for the `forge_reviews` plugin.
//!
//! The forge CLI (`gh`, `glab`, `tea`) never runs on the UI thread. A command here either
//! changes the view at once or queues a request; the answers arrive in
//! [`Controller::poll_forge`]. The last list answer outlives the workbench, so the plugin's
//! panel and a reopened workbench show it without asking again.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use zeile_core::Severity;
use zeile_plugin_host::HostSnapshot;
use zeile_protocol::{
    Action, ForgeCheckInfo, ForgeCommentInfo, ForgeDetailInfo, ForgeDetailRequest, ForgeListInfo,
    ForgeReviewInfo, MAX_FORGE_BODY_BYTES, MAX_FORGE_CHECKS, MAX_FORGE_COMMENTS, MAX_FORGE_REVIEWS,
    json_payload,
};
use zeile_services::{
    ChecksRollup, ForgeAction, ForgeKind, ForgeReply, ForgeStatus, RequestId, ReviewCheck,
    ReviewComment, ReviewDetail, ReviewSummary, ReviewVerdict,
};
use zeile_ui_rune::{
    GitCreateReviewComposer, GitReviewCheckView, GitReviewCommentView, GitReviewDetailView,
    GitReviewFilter, GitReviewSummaryView, GitSubmitReviewComposer, GitWorkbenchCmd,
    GitWorkbenchFocus, GitWorkbenchTab, GitWorkbenchView,
};

use crate::controller::Controller;
use crate::git_workbench::{DiffTarget, multi_file_hunks, only_binary};

/// The built-in plugin that lists reviews in a panel.
pub(crate) const FORGE_PLUGIN: &str = "forge_reviews";
/// Open reviews one list request asks for.
pub(crate) const REVIEW_LIMIT: usize = 50;
/// What the top strip shows while the list loads.
const LOADING_REVIEWS: &str = "Loading reviews…";

/// What the forge last answered. It outlives the workbench view.
#[derive(Debug, Default)]
pub(crate) struct ForgeCache {
    /// The repository's forge, as last detected.
    status: ForgeStatus,
    /// Its open reviews, as the forge orders them.
    reviews: Vec<ReviewSummary>,
    /// A list answer has arrived (the forge may still be unusable).
    pub(crate) loaded: bool,
    /// The newest list request; an answer to an older one is stale.
    list_request: Option<RequestId>,
    /// The answer of `editor.forge_list_json`, once a list was asked for.
    list_json: Option<String>,
    /// The answers of `editor.forge_detail_json`, by review number.
    details: BTreeMap<i64, String>,
}

impl ForgeCache {
    /// Puts the forge and its reviews into `view`. Until the first answer the forge is not
    /// ready, and the hint says that it is being looked for.
    pub(crate) fn fill_view(&self, view: &mut GitWorkbenchView) {
        let now = unix_now();
        view.forge_label = forge_label(&self.status);
        self.status
            .kind
            .review_noun()
            .clone_into(&mut view.forge_review_noun);
        view.forge_ready = self.loaded && self.status.is_ready();
        view.forge_hint = if self.loaded {
            self.status.detail.clone()
        } else if self.list_request.is_some() {
            "Looking for this repository's forge…".to_owned()
        } else {
            String::new()
        };
        view.reviews = self.reviews.iter().map(|r| review_view(r, now)).collect();
    }

    /// Fills the forge answers of a plugin snapshot.
    pub(crate) fn fill_snapshot(&self, snap: &mut HostSnapshot) {
        if let Some(json) = &self.list_json {
            snap.forge_list_json.clone_from(json);
        }
        snap.forge_details.clone_from(&self.details);
    }

    /// One review in the forge's words: `pull request`, `merge request`, or `review`.
    fn noun(&self) -> &'static str {
        match self.status.kind {
            ForgeKind::GitHub | ForgeKind::Gitea => "pull request",
            ForgeKind::GitLab => "merge request",
            ForgeKind::Unknown => "review",
        }
    }

    /// The title of review `number`, when the list has it.
    fn title_of(&self, number: u64) -> Option<&str> {
        self.reviews
            .iter()
            .find(|r| r.number == number)
            .map(|r| r.title.as_str())
    }

    /// Renders the list for `editor.forge_list_json`.
    fn rebuild_list_json(&mut self) {
        self.list_json = json_payload(&list_info(&self.status, &self.reviews)).ok();
    }

    /// Keeps the detail of review `number` for `editor.forge_detail_json`.
    fn keep_detail(&mut self, number: u64, detail: &ReviewDetail) {
        let (Ok(key), Ok(json)) = (i64::try_from(number), json_payload(&detail_info(detail)))
        else {
            return;
        };
        self.details.insert(key, json);
        // Reviews count up, so the lowest number is the oldest one.
        while self.details.len() > MAX_FORGE_REVIEWS {
            self.details.pop_first();
        }
    }
}

// ----- conversions --------------------------------------------------------------------

/// Seconds since the Unix epoch.
fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Days from 1970-01-01 to `y-m-d` (proleptic Gregorian).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The Unix time of an ISO 8601 timestamp such as `2026-12-10T09:30:00Z`,
/// `2026-12-10T09:30:00.123+01:00`, or `2026-12-10 09:30:00`; `None` for anything else.
/// Without an offset the time is read as UTC.
fn parse_iso8601(iso: &str) -> Option<i64> {
    let iso = iso.trim();
    let digits = |range: std::ops::Range<usize>| -> Option<i64> {
        let part = iso.get(range)?;
        part.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| part.parse().ok())
            .flatten()
    };
    let sep = |at: usize, any: &[u8]| iso.as_bytes().get(at).is_some_and(|b| any.contains(b));
    if !(sep(4, b"-") && sep(7, b"-") && sep(10, b"Tt ") && sep(13, b":") && sep(16, b":")) {
        return None;
    }
    let (y, m, d) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
    let (h, min, s) = (digits(11..13)?, digits(14..16)?, digits(17..19)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || h > 23 || min > 59 || s > 60 {
        return None;
    }
    let mut rest = iso.get(19..)?;
    if let Some(fraction) = rest.strip_prefix('.') {
        rest = fraction.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    let offset = match rest.trim() {
        "" | "Z" | "z" => 0,
        zone => {
            let sign = match zone.as_bytes().first()? {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let zone: String = zone[1..].chars().filter(|c| *c != ':').collect();
            if zone.len() != 4 || !zone.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let hours: i64 = zone[..2].parse().ok()?;
            let minutes: i64 = zone[2..].parse().ok()?;
            sign * (hours * 3600 + minutes * 60)
        }
    };
    Some(days_from_civil(y, m, d) * 86_400 + h * 3600 + min * 60 + s - offset)
}

/// How long ago an ISO 8601 timestamp was, seen from Unix time `now`: `just now`,
/// `5 minutes ago`, `3 hours ago`, `yesterday`, `12 days ago`, then the date. Text that is
/// not a timestamp comes back unchanged, so nothing the forge said is lost.
fn relative_age(iso: &str, now: i64) -> String {
    let Some(then) = parse_iso8601(iso) else {
        return iso.trim().to_owned();
    };
    let plural = |n: i64, unit: &str| {
        if n == 1 {
            format!("1 {unit} ago")
        } else {
            format!("{n} {unit}s ago")
        }
    };
    match now - then {
        i64::MIN..=59 => "just now".to_owned(),
        secs @ 60..=3599 => plural(secs / 60, "minute"),
        secs @ 3600..=86_399 => plural(secs / 3600, "hour"),
        86_400..=172_799 => "yesterday".to_owned(),
        secs @ 172_800..=2_591_999 => plural(secs / 86_400, "day"),
        _ => iso.trim().chars().take(10).collect(),
    }
}

/// `GitHub (gh)`, or nothing for an unknown forge.
fn forge_label(status: &ForgeStatus) -> String {
    match status.kind {
        ForgeKind::Unknown => String::new(),
        kind if status.cli_name.is_empty() => kind.label().to_owned(),
        kind => format!("{} ({})", kind.label(), status.cli_name),
    }
}

/// The CI rollup as the Reviews list words it.
const fn checks_word(checks: ChecksRollup) -> &'static str {
    match checks {
        ChecksRollup::Pass => "pass",
        ChecksRollup::Fail => "fail",
        ChecksRollup::Pending => "pending",
        ChecksRollup::None => "",
    }
}

/// The CI rollup as `editor.ForgeReview.ci_status` words it.
const fn ci_status(checks: ChecksRollup) -> &'static str {
    match checks {
        ChecksRollup::Pass => "passing",
        ChecksRollup::Fail => "failing",
        ChecksRollup::Pending => "pending",
        ChecksRollup::None => "",
    }
}

/// One check as `editor.ForgeCheck.status` words it: `passing`, `failing`, `pending`, or
/// `skipped`. A conclusion decides; a check without one goes by its run state.
fn check_status(check: &ReviewCheck) -> &'static str {
    match check.conclusion.trim().to_ascii_lowercase().as_str() {
        "success" | "pass" | "passed" => return "passing",
        "skipped" | "neutral" | "stale" => return "skipped",
        "failure" | "fail" | "failed" | "error" | "cancelled" | "canceled" | "timed_out"
        | "action_required" | "startup_failure" => return "failing",
        _ => {}
    }
    match check.status.trim().to_ascii_lowercase().as_str() {
        "completed" | "success" => "passing",
        "failed" | "failure" | "error" | "cancelled" | "canceled" => "failing",
        "skipped" | "manual" => "skipped",
        _ => "pending",
    }
}

/// A review as a row of the Reviews list.
fn review_view(r: &ReviewSummary, now: i64) -> GitReviewSummaryView {
    GitReviewSummaryView {
        number: r.number,
        title: r.title.clone(),
        author: r.author.clone(),
        draft: r.draft,
        head_branch: r.head_branch.clone(),
        base_branch: r.base_branch.clone(),
        review_decision: r.review_decision.to_ascii_lowercase(),
        checks: checks_word(r.checks).to_owned(),
        comments_count: r.comments_count,
        additions: r.additions,
        deletions: r.deletions,
        updated_at: relative_age(&r.updated_at, now),
        is_mine: r.is_mine,
        review_requested: r.review_requested,
    }
}

/// `src/main.rs:42` of an inline comment.
fn comment_location(c: &ReviewComment) -> Option<String> {
    let path = c.path.as_deref().filter(|p| !p.is_empty())?;
    Some(match c.line {
        Some(line) => format!("{path}:{line}"),
        None => path.to_owned(),
    })
}

/// A review's description, checks, and comments as the card above its diff shows them.
fn detail_view(detail: &ReviewDetail, number: u64, now: i64) -> GitReviewDetailView {
    GitReviewDetailView {
        number,
        body: detail.body.clone(),
        checks: detail
            .checks
            .iter()
            .map(|c| GitReviewCheckView {
                name: c.name.clone(),
                status: c.status.to_ascii_lowercase(),
                conclusion: c.conclusion.to_ascii_lowercase(),
            })
            .collect(),
        comments: detail
            .comments
            .iter()
            .map(|c| GitReviewCommentView {
                author: c.author.clone(),
                body: c.body.clone(),
                created_at: relative_age(&c.created_at, now),
                location: comment_location(c),
            })
            .collect(),
        files_count: detail.files.len(),
    }
}

/// `text` cut to at most `max` bytes on a character boundary.
fn clip_bytes(text: &str, max: usize) -> String {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// A review as `editor.ForgeReview`.
fn review_info(r: &ReviewSummary) -> ForgeReviewInfo {
    let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
    ForgeReviewInfo {
        number: i64::try_from(r.number).unwrap_or(i64::MAX),
        title: r.title.clone(),
        author: r.author.clone(),
        state: r.state.clone(),
        draft: r.draft,
        source_branch: r.head_branch.clone(),
        target_branch: r.base_branch.clone(),
        additions: count(r.additions),
        deletions: count(r.deletions),
        review_decision: r.review_decision.to_ascii_lowercase(),
        ci_status: ci_status(r.checks).to_owned(),
        mine: r.is_mine,
        review_requested: r.review_requested,
        url: r.url.clone(),
        updated: r.updated_at.clone(),
    }
}

/// The forge and its reviews as `editor.ForgeList`, at most [`MAX_FORGE_REVIEWS`].
fn list_info(status: &ForgeStatus, reviews: &[ReviewSummary]) -> ForgeListInfo {
    let (forge, review_noun) = match status.kind {
        ForgeKind::GitHub => ("github", "Pull Request"),
        ForgeKind::GitLab => ("gitlab", "Merge Request"),
        ForgeKind::Gitea => ("gitea", "Pull Request"),
        ForgeKind::Unknown => ("", ""),
    };
    ForgeListInfo {
        forge: forge.to_owned(),
        review_noun: review_noun.to_owned(),
        cli_name: status.cli_name.clone(),
        cli_available: status.cli_available,
        authenticated: status.authenticated,
        detail: status.detail.clone(),
        reviews: reviews
            .iter()
            .take(MAX_FORGE_REVIEWS)
            .map(review_info)
            .collect(),
    }
}

/// What plugins read while the first list is on its way: a forge that works and has
/// nothing to show yet, so the panel says that it is loading and not that a tool is missing.
fn loading_list_info() -> ForgeListInfo {
    ForgeListInfo {
        cli_available: true,
        authenticated: true,
        detail: LOADING_REVIEWS.to_owned(),
        ..ForgeListInfo::default()
    }
}

/// A review as `editor.ForgeDetail`: bodies cut to [`MAX_FORGE_BODY_BYTES`], the first
/// [`MAX_FORGE_CHECKS`] checks, and the newest [`MAX_FORGE_COMMENTS`] comments.
fn detail_info(detail: &ReviewDetail) -> ForgeDetailInfo {
    let comments = &detail.comments[detail.comments.len().saturating_sub(MAX_FORGE_COMMENTS)..];
    ForgeDetailInfo {
        summary: review_info(&detail.summary),
        body: clip_bytes(&detail.body, MAX_FORGE_BODY_BYTES),
        checks: detail
            .checks
            .iter()
            .take(MAX_FORGE_CHECKS)
            .map(|c| ForgeCheckInfo {
                name: c.name.clone(),
                status: check_status(c).to_owned(),
                url: String::new(),
            })
            .collect(),
        comments: comments
            .iter()
            .map(|c| ForgeCommentInfo {
                author: c.author.clone(),
                body: clip_bytes(&c.body, MAX_FORGE_BODY_BYTES),
                path: c.path.clone().unwrap_or_default(),
                // The forge counts lines from 1, plugins from 0.
                line: c.line.map_or(0, |l| l.saturating_sub(1) as usize),
            })
            .collect(),
        file_count: detail.files.len(),
    }
}

/// `verdict` when it is one the verdict composer offers, otherwise `comment`.
pub(crate) fn known_verdict(verdict: &str) -> &'static str {
    GitSubmitReviewComposer::VERDICTS
        .iter()
        .map(|(v, _)| *v)
        .find(|v| *v == verdict)
        .unwrap_or(GitSubmitReviewComposer::COMMENT)
}

/// The services' verdict for a composer or plugin verdict word.
fn review_verdict(verdict: &str) -> Option<ReviewVerdict> {
    match verdict {
        GitSubmitReviewComposer::APPROVE => Some(ReviewVerdict::Approve),
        GitSubmitReviewComposer::REQUEST_CHANGES => Some(ReviewVerdict::RequestChanges),
        GitSubmitReviewComposer::COMMENT => Some(ReviewVerdict::Comment),
        _ => None,
    }
}

/// `Text` with its first letter in upper case.
fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

impl Controller {
    // ----- requests ---------------------------------------------------------------------

    /// Shows `label` in the workbench's top strip until the answer to `id` arrives.
    fn forge_busy(&mut self, id: RequestId, label: String) {
        if let Some(view) = &mut self.git.view {
            view.busy = Some(label.clone());
            self.git.forge_busy = Some((id, label));
        }
    }

    /// The answer to `id` arrived: its pill goes, unless Git put up another one meanwhile.
    fn forge_done(&mut self, id: RequestId) {
        if !matches!(&self.git.forge_busy, Some((waiting, _)) if *waiting <= id) {
            return;
        }
        let Some((_, label)) = self.git.forge_busy.take() else {
            return;
        };
        if let Some(view) = &mut self.git.view
            && view.busy.as_deref() == Some(label.as_str())
        {
            view.busy = None;
        }
    }

    /// Plugins read the forge through the snapshot: something in it changed.
    fn forge_changed(&mut self) {
        self.inputs_rev = self.inputs_rev.wrapping_add(1);
        self.refresh_plugin(FORGE_PLUGIN);
    }

    /// Asks the forge for its open reviews; the answer arrives in [`Self::poll_forge`].
    pub(crate) fn request_forge_list(&mut self) {
        if self.offline {
            return;
        }
        let id = self.hub.request_forge_list(REVIEW_LIMIT);
        self.forge.list_request = Some(id);
        self.forge_busy(id, LOADING_REVIEWS.to_owned());
        if !self.forge.loaded {
            if self.forge.list_json.is_none() {
                self.forge.list_json = json_payload(&loading_list_info()).ok();
                self.forge_changed();
            }
            if let Some(view) = &mut self.git.view {
                self.forge.fill_view(view);
            }
        }
        self.bump();
    }

    /// Asks for the reviews unless they were asked for before: the Reviews tab or the
    /// plugin's panel shows for the first time.
    pub(crate) fn ensure_forge_list(&mut self) {
        if self.forge.list_request.is_none() {
            self.request_forge_list();
        }
    }

    /// Queues a forge mutation's request and names it in the top strip.
    fn forge_action_sent(&mut self, id: RequestId, label: String) {
        self.forge_busy(id, label);
        self.bump();
    }

    /// Opens a review of the current branch against `base` (the forge's default branch
    /// when empty).
    pub(crate) fn forge_create(&mut self, title: &str, body: &str, base: &str, draft: bool) {
        if self.offline {
            return;
        }
        let id = self.hub.request_forge_create(title, body, base, draft);
        let label = format!("Opening {}…", self.forge.noun());
        self.forge_action_sent(id, label);
    }

    /// Approves, requests changes on, or comments on review `number`.
    pub(crate) fn forge_review(&mut self, number: u64, verdict: ReviewVerdict, body: &str) {
        if self.offline {
            return;
        }
        let id = self.hub.request_forge_review(number, verdict, body);
        let label = match verdict {
            ReviewVerdict::Approve => format!("Approving #{number}…"),
            ReviewVerdict::RequestChanges => format!("Requesting changes on #{number}…"),
            ReviewVerdict::Comment => format!("Commenting on #{number}…"),
        };
        self.forge_action_sent(id, label);
    }

    /// Checks the branch of review `number` out.
    pub(crate) fn forge_checkout(&mut self, number: u64) {
        if self.offline {
            return;
        }
        let id = self.hub.request_forge_checkout(number);
        self.forge_action_sent(id, format!("Checking out #{number}…"));
    }

    /// Merges review `number`, squashing its commits when `squash`.
    pub(crate) fn forge_merge(&mut self, number: u64, squash: bool) {
        if self.offline {
            return;
        }
        let id = self.hub.request_forge_merge(number, squash);
        self.forge_action_sent(id, format!("Merging #{number}…"));
    }

    // ----- opening ----------------------------------------------------------------------

    /// `open_reviews`: the Git Workbench on its Reviews tab with a fresh list. Asked again
    /// while that tab is up, it closes the workbench, like the other rail buttons.
    pub(crate) fn toggle_reviews(&mut self) {
        if self
            .git
            .view
            .as_ref()
            .is_some_and(|v| v.tab == GitWorkbenchTab::Reviews)
        {
            self.close_git_workbench();
        } else {
            self.open_reviews();
        }
    }

    /// Shows the Reviews tab (opening the workbench when it is closed) and lists the
    /// forge's reviews again.
    pub(crate) fn open_reviews(&mut self) {
        match &mut self.git.view {
            None => self.open_git_workbench_on(GitWorkbenchTab::Reviews),
            Some(view) if view.tab != GitWorkbenchTab::Reviews => {
                view.tab = GitWorkbenchTab::Reviews;
                view.selected_index = 0;
                view.selected_hunk = 0;
                view.focus = GitWorkbenchFocus::List;
            }
            Some(_) => {}
        }
        self.request_forge_list();
        self.request_selected_diff();
        self.bump();
    }

    /// `forge:open_workbench`: the Reviews tab on review `number` (0 keeps the selection).
    /// A review the filter hides shows under All; one the list does not have yet is
    /// selected as soon as the list arrives.
    fn open_review_in_workbench(&mut self, number: u64) {
        self.open_reviews();
        if number == 0 {
            return;
        }
        self.git.pending_review = Some(number);
        if let Some(view) = &mut self.git.view
            && !view.filtered_reviews().any(|r| r.number == number)
        {
            view.review_filter = GitReviewFilter::All;
        }
        self.sync_reviews_view();
    }

    /// The `forge_reviews` actions that belong to the editor: `forge:open_create` and
    /// `forge:open_workbench`. Returns whether `action` was one of them.
    pub(crate) fn forge_host_action(&mut self, plugin: &str, action: &Action) -> bool {
        if plugin != FORGE_PLUGIN {
            return false;
        }
        match action.name.as_str() {
            "forge:open_create" => {
                self.open_reviews();
                self.git_command(GitWorkbenchCmd::OpenCreateReview);
            }
            "forge:open_workbench" => {
                self.open_review_in_workbench(u64::try_from(action.int_arg).unwrap_or(0));
            }
            _ => return false,
        }
        true
    }

    /// The host's answer to a `forge.refresh` work request of a plugin.
    pub(crate) fn forge_refresh_work(&mut self) {
        self.git.review_stale = true;
        self.request_forge_list();
    }

    /// The host's answer to a `forge.detail` work request of a plugin.
    pub(crate) fn forge_detail_work(&mut self, plugin: &str, payload_json: &str) {
        let number = serde_json::from_str::<ForgeDetailRequest>(payload_json)
            .ok()
            .and_then(|req| u64::try_from(req.number).ok())
            .filter(|n| *n > 0);
        match number {
            Some(number) if !self.offline => {
                self.hub.request_forge_detail(number);
            }
            Some(_) => {}
            None => self.status(
                Severity::Warning,
                format!("plugin {plugin}: forge.detail needs a review number"),
            ),
        }
    }

    /// A `forge_review` write of a plugin; the broker checked the verdict and the number.
    pub(crate) fn forge_review_write(
        &mut self,
        plugin: &str,
        number: i64,
        verdict: &str,
        body: &str,
    ) {
        match (
            u64::try_from(number).ok().filter(|n| *n > 0),
            review_verdict(verdict),
        ) {
            (Some(number), Some(verdict)) => self.forge_review(number, verdict, body),
            _ => self.status(
                Severity::Error,
                format!("plugin {plugin}: forge review refused: #{number} {verdict:?}"),
            ),
        }
    }

    /// A `forge_checkout` write of a plugin.
    pub(crate) fn forge_checkout_write(&mut self, plugin: &str, number: i64) {
        match u64::try_from(number).ok().filter(|n| *n > 0) {
            Some(number) => self.forge_checkout(number),
            None => self.status(
                Severity::Error,
                format!("plugin {plugin}: forge checkout refused: #{number}"),
            ),
        }
    }

    // ----- composers --------------------------------------------------------------------

    /// Opens the new pull/merge request composer for the current branch.
    pub(crate) fn open_create_review(&mut self) {
        let Some(view) = &mut self.git.view else {
            return;
        };
        if !view.forge_ready {
            let hint = if view.forge_hint.trim().is_empty() {
                "Install gh, glab, or tea and sign in.".to_owned()
            } else {
                view.forge_hint.clone()
            };
            // The list is still loading: say so once it has an answer.
            if self.forge.loaded || self.offline {
                self.toast("warning", "No forge connected", &hint);
            }
            return;
        }
        view.composer = None;
        view.prompt = None;
        view.submit_review = None;
        view.create_review = Some(GitCreateReviewComposer::default());
    }

    /// Creates the review the composer describes.
    pub(crate) fn submit_create_review(&mut self) {
        let Some(view) = &mut self.git.view else {
            return;
        };
        let Some(composer) = &view.create_review else {
            return;
        };
        if !composer.can_submit() {
            let title = format!("{} needs a title", capitalized(self.forge.noun()));
            self.toast("warning", title, "");
            return;
        }
        let Some(composer) = view.create_review.take() else {
            return;
        };
        self.forge_create(
            composer.title.trim(),
            composer.body.trim(),
            composer.base.trim(),
            composer.draft,
        );
    }

    /// Submits the verdict the composer describes.
    pub(crate) fn submit_review_verdict(&mut self) {
        let Some(view) = &mut self.git.view else {
            return;
        };
        let Some(composer) = &view.submit_review else {
            return;
        };
        let Some(verdict) = review_verdict(&composer.verdict) else {
            return;
        };
        if !composer.can_submit() {
            let title = format!("{} needs a message", composer.verdict_label());
            self.toast("warning", title, "");
            return;
        }
        let Some(composer) = view.submit_review.take() else {
            return;
        };
        self.forge_review(composer.number, verdict, composer.body.trim());
    }

    // ----- answers ----------------------------------------------------------------------

    /// Applies every forge answer that has arrived.
    pub(crate) fn poll_forge(&mut self) {
        let replies = self.hub.poll_forge();
        if replies.is_empty() || self.offline {
            return;
        }
        for reply in replies {
            self.on_forge_reply(reply);
        }
        self.bump();
    }

    /// Applies one forge answer.
    pub(crate) fn on_forge_reply(&mut self, reply: ForgeReply) {
        match reply {
            ForgeReply::List { request_id, result } => self.on_forge_list(request_id, result),
            ForgeReply::Detail { number, result, .. } => {
                self.on_forge_detail(number, result.map(|detail| *detail));
            }
            ForgeReply::Action {
                request_id,
                action,
                result,
            } => self.on_forge_action(request_id, &action, result),
            ForgeReply::CommitDiff { rev, result, .. } => self.on_git_commit_diff(&rev, result),
        }
    }

    fn on_forge_list(
        &mut self,
        request_id: RequestId,
        result: Result<(ForgeStatus, Vec<ReviewSummary>), String>,
    ) {
        // A newer refresh is on its way with a fresher list.
        if self.forge.list_request.is_some_and(|r| r > request_id) {
            return;
        }
        self.forge_done(request_id);
        match result {
            Ok((status, reviews)) => {
                self.forge.status = status;
                self.forge.reviews = reviews;
            }
            // A refresh that failed keeps the list it could not replace.
            Err(e) if self.forge.loaded && self.forge.status.is_ready() => {
                let title = format!("Could not refresh {}s", self.forge.noun());
                self.toast("warning", title, e.trim());
                return;
            }
            Err(e) => {
                self.forge.status = ForgeStatus {
                    detail: e.trim().to_owned(),
                    ..ForgeStatus::default()
                };
                self.forge.reviews.clear();
            }
        }
        self.forge.loaded = true;
        self.forge.rebuild_list_json();
        let listed: Vec<i64> = self
            .forge
            .reviews
            .iter()
            .filter_map(|r| i64::try_from(r.number).ok())
            .collect();
        self.forge.details.retain(|n, _| listed.contains(n));
        self.forge_changed();
        self.sync_reviews_view();
    }

    /// Puts what the forge last answered into the open workbench, keeps the selected
    /// review selected, and loads the selected review on the Reviews tab.
    fn sync_reviews_view(&mut self) {
        let Some(view) = &mut self.git.view else {
            return;
        };
        let before = view.selected_review().cloned();
        // A review asked for by number waits for a list that can have it.
        let wanted = if self.forge.loaded {
            self.git.pending_review.take()
        } else {
            self.git.pending_review
        }
        .or_else(|| before.as_ref().map(|r| r.number));
        self.forge.fill_view(view);
        if view.tab != GitWorkbenchTab::Reviews {
            return;
        }
        let at = wanted.and_then(|n| view.filtered_reviews().position(|r| r.number == n));
        view.selected_index = at
            .unwrap_or(view.selected_index)
            .min(view.list_len().saturating_sub(1));
        // The same review with another verdict, CI state, or comment count: its detail is
        // out of date.
        if view.selected_review() != before.as_ref() {
            self.git.review_stale = true;
        }
        self.request_selected_diff();
    }

    fn on_forge_detail(&mut self, number: u64, result: Result<ReviewDetail, String>) {
        let shown = matches!(
            &self.git.target,
            Some(DiffTarget::Review { number: n, .. }) if *n == number
        );
        let now = unix_now();
        match result {
            Ok(detail) => {
                self.forge.keep_detail(number, &detail);
                self.forge_changed();
                if shown && let Some(view) = &mut self.git.view {
                    view.review_detail = Some(detail_view(&detail, number, now));
                    view.diff_hunks = multi_file_hunks(&detail.files);
                    view.diff_binary = only_binary(&detail.files);
                    view.diff_staged = false;
                    Self::settle_hunk_selection(view);
                }
            }
            Err(e) => {
                let e = e.trim();
                // The card says why there is nothing under it.
                if shown && let Some(view) = &mut self.git.view {
                    view.review_detail = Some(GitReviewDetailView {
                        number,
                        body: format!("Could not load this {}: {e}", self.forge.noun()),
                        ..GitReviewDetailView::default()
                    });
                    view.diff_hunks.clear();
                    view.diff_binary = false;
                    Self::settle_hunk_selection(view);
                }
                self.ws
                    .set_status(Severity::Warning, format!("review #{number}: {e}"));
            }
        }
    }

    /// The toast for a finished forge action: its title and detail.
    fn forge_success_toast(&self, action: &ForgeAction, message: &str) -> (String, String) {
        let first = message.lines().next().unwrap_or_default().trim().to_owned();
        let about = |number: u64| {
            self.forge
                .title_of(number)
                .map_or(first.clone(), str::to_owned)
        };
        match action {
            ForgeAction::Create { draft, .. } => {
                let noun = self.forge.noun();
                let title = if *draft {
                    format!("Draft {noun} opened")
                } else {
                    format!("{} opened", capitalized(noun))
                };
                (title, first)
            }
            ForgeAction::Review {
                number, verdict, ..
            } => {
                let title = match verdict {
                    ReviewVerdict::Approve => format!("Approved #{number}"),
                    ReviewVerdict::RequestChanges => format!("Requested changes on #{number}"),
                    ReviewVerdict::Comment => format!("Commented on #{number}"),
                };
                (title, about(*number))
            }
            ForgeAction::Checkout(number) => (format!("Checked out #{number}"), about(*number)),
            ForgeAction::Merge {
                number,
                squash: true,
            } => (format!("Squash-merged #{number}"), about(*number)),
            ForgeAction::Merge { number, .. } => (format!("Merged #{number}"), about(*number)),
        }
    }

    /// A forge action finished: says how it went and lists the reviews again. A checkout
    /// or merge moved `HEAD`, so the rest of the editor follows too.
    fn on_forge_action(
        &mut self,
        request_id: RequestId,
        action: &ForgeAction,
        result: Result<String, String>,
    ) {
        self.forge_done(request_id);
        match result {
            Ok(message) => {
                let (title, detail) = self.forge_success_toast(action, &message);
                self.toast("success", title, &detail);
            }
            Err(e) => self.toast("error", format!("{} failed", action.label()), e.trim()),
        }
        self.git.review_stale = true;
        self.request_forge_list();
        if action.changes_worktree() {
            if self.git.view.is_some() {
                self.request_git_snapshot();
            }
            self.refresh_git_status();
            self.refresh_branch();
            self.refresh_git_gutters();
        }
    }
}

#[cfg(test)]
mod unit {
    use super::*;

    /// 2026-12-10T12:00:00Z.
    const NOON: i64 = 1_796_904_000;

    #[test]
    fn timestamps_read_as_how_long_ago() {
        assert_eq!(parse_iso8601("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso8601("2026-12-10T12:00:00Z"), Some(NOON));
        // An offset and a fraction of a second name the same instant.
        assert_eq!(parse_iso8601("2026-12-10T13:00:00.250+01:00"), Some(NOON));
        assert_eq!(parse_iso8601("2026-12-10 07:00:00 -0500"), Some(NOON));
        assert_eq!(parse_iso8601("2026-12-10T12:00:00"), Some(NOON));
        for bad in [
            "",
            "yesterday",
            "2026-13-10T12:00:00Z",
            "2026-12-10",
            "2026-12-10T12:00:00 UTC",
        ] {
            assert_eq!(parse_iso8601(bad), None, "{bad:?}");
        }

        let ago = |iso: &str| relative_age(iso, NOON);
        assert_eq!(ago("2026-12-10T11:59:30Z"), "just now");
        // A clock a little ahead of ours is still now.
        assert_eq!(ago("2026-12-10T12:00:20Z"), "just now");
        assert_eq!(ago("2026-12-10T11:59:00Z"), "1 minute ago");
        assert_eq!(ago("2026-12-10T11:15:00Z"), "45 minutes ago");
        assert_eq!(ago("2026-12-10T09:30:00Z"), "2 hours ago");
        assert_eq!(ago("2026-12-09T10:00:00Z"), "yesterday");
        assert_eq!(ago("2026-11-28T12:00:00Z"), "12 days ago");
        assert_eq!(ago("2026-03-01T08:00:00Z"), "2026-03-01");
        // What is not a timestamp stays as the forge wrote it.
        assert_eq!(ago(" 2 hours ago "), "2 hours ago");
        assert_eq!(ago(""), "");
    }

    fn summary(number: u64, checks: ChecksRollup, decision: &str) -> ReviewSummary {
        ReviewSummary {
            number,
            title: format!("Review {number}"),
            author: "ada".to_owned(),
            state: "open".to_owned(),
            head_branch: "feat/x".to_owned(),
            base_branch: "main".to_owned(),
            review_decision: decision.to_owned(),
            checks,
            additions: 128,
            deletions: 34,
            updated_at: "2026-12-10T09:30:00Z".to_owned(),
            url: format!("https://github.com/o/r/pull/{number}"),
            is_mine: number == 42,
            ..ReviewSummary::default()
        }
    }

    #[test]
    fn reviews_map_to_the_list_rows_and_the_plugin_payload() {
        let r = summary(42, ChecksRollup::Fail, "CHANGES_REQUESTED");
        let row = review_view(&r, NOON);
        assert_eq!(
            (row.checks.as_str(), row.review_decision.as_str()),
            ("fail", "changes_requested")
        );
        assert!(row.ci_failed() && row.changes_requested() && row.is_mine);
        assert_eq!(row.updated_at, "2 hours ago");
        assert_eq!(
            [
                ChecksRollup::Pass,
                ChecksRollup::Pending,
                ChecksRollup::None
            ]
            .map(checks_word),
            ["pass", "pending", ""]
        );

        let info = review_info(&r);
        assert_eq!(
            (info.source_branch.as_str(), info.target_branch.as_str()),
            ("feat/x", "main")
        );
        assert_eq!(
            (info.ci_status.as_str(), info.review_decision.as_str()),
            ("failing", "changes_requested")
        );
        assert!(info.mine);
        assert_eq!(
            info.updated, "2026-12-10T09:30:00Z",
            "plugins get the timestamp"
        );
        assert_eq!(
            [
                ChecksRollup::Pass,
                ChecksRollup::Pending,
                ChecksRollup::None
            ]
            .map(ci_status),
            ["passing", "pending", ""]
        );
    }

    #[test]
    fn the_plugin_list_names_the_forge_and_is_capped() {
        let status = ForgeStatus {
            kind: ForgeKind::GitLab,
            cli_name: "glab".to_owned(),
            cli_available: true,
            authenticated: true,
            ..ForgeStatus::default()
        };
        assert_eq!(forge_label(&status), "GitLab (glab)");
        assert_eq!(forge_label(&ForgeStatus::default()), "");
        let reviews: Vec<ReviewSummary> = (1..=130)
            .map(|n| summary(n, ChecksRollup::Pass, "approved"))
            .collect();
        let info = list_info(&status, &reviews);
        assert_eq!(
            (
                info.forge.as_str(),
                info.review_noun.as_str(),
                info.cli_name.as_str()
            ),
            ("gitlab", "Merge Request", "glab")
        );
        assert_eq!(info.reviews.len(), MAX_FORGE_REVIEWS);
        assert_eq!(info.reviews[0].number, 1);
        // An unknown forge leaves the wording to the plugin.
        let unknown = list_info(&ForgeStatus::default(), &[]);
        assert_eq!(
            (unknown.forge.as_str(), unknown.review_noun.as_str()),
            ("", "")
        );
        assert!(!unknown.cli_available);
        // While the first list loads, the panel must not ask for a tool to be installed.
        let loading = loading_list_info();
        assert!(loading.cli_available && loading.authenticated && loading.reviews.is_empty());
    }

    #[test]
    fn the_plugin_detail_is_bounded() {
        let check = |name: &str, status: &str, conclusion: &str| ReviewCheck {
            name: name.to_owned(),
            status: status.to_owned(),
            conclusion: conclusion.to_owned(),
        };
        let detail = ReviewDetail {
            summary: summary(42, ChecksRollup::Pending, "approved"),
            // `é` is two bytes: the cut may not split it.
            body: "é".repeat(MAX_FORGE_BODY_BYTES),
            checks: vec![
                check("clippy", "completed", "success"),
                check("tests", "completed", "failure"),
                check("macos-15", "in_progress", ""),
                check("docs", "completed", "skipped"),
                check("legacy", "completed", ""),
            ],
            comments: (0..MAX_FORGE_COMMENTS + 5)
                .map(|n| ReviewComment {
                    author: "grace".to_owned(),
                    body: format!("comment {n}"),
                    created_at: String::new(),
                    path: (n % 2 == 0).then(|| "src/main.rs".to_owned()),
                    line: (n % 2 == 0).then_some(42),
                })
                .collect(),
            files: Vec::new(),
        };
        let info = detail_info(&detail);
        assert_eq!(info.body.len(), MAX_FORGE_BODY_BYTES);
        assert!(info.body.chars().all(|c| c == 'é'));
        assert_eq!(
            info.checks
                .iter()
                .map(|c| c.status.as_str())
                .collect::<Vec<_>>(),
            ["passing", "failing", "pending", "skipped", "passing"]
        );
        // The newest comments stay, oldest first; a code comment's line counts from 0.
        assert_eq!(info.comments.len(), MAX_FORGE_COMMENTS);
        assert_eq!(info.comments[0].body, "comment 5");
        let inline = &info.comments[1];
        assert_eq!((inline.path.as_str(), inline.line), ("src/main.rs", 41));
        assert_eq!(
            (info.comments[0].path.as_str(), info.comments[0].line),
            ("", 0)
        );

        let view = detail_view(&detail, 42, NOON);
        assert_eq!(view.number, 42);
        assert_eq!(view.comments[0].location.as_deref(), Some("src/main.rs:42"));
        assert_eq!(view.comments[1].location, None);
        assert_eq!(view.checks[2].conclusion, "");
    }

    #[test]
    fn verdict_words_map_to_the_services() {
        assert_eq!(known_verdict("approve"), "approve");
        assert_eq!(known_verdict("request_changes"), "request_changes");
        assert_eq!(known_verdict("merge"), "comment");
        assert_eq!(review_verdict("approve"), Some(ReviewVerdict::Approve));
        assert_eq!(
            review_verdict("request_changes"),
            Some(ReviewVerdict::RequestChanges)
        );
        assert_eq!(review_verdict("comment"), Some(ReviewVerdict::Comment));
        assert_eq!(review_verdict("merge"), None);
        // The composer's verdicts are the ones plugins may send.
        assert_eq!(
            GitSubmitReviewComposer::VERDICTS.map(|(v, _)| v).as_slice(),
            zeile_protocol::FORGE_REVIEW_VERDICTS
        );
        assert_eq!(capitalized("pull request"), "Pull request");
        assert_eq!(capitalized(""), "");
    }
}
