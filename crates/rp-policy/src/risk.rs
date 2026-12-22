//! Built-in risk signals, from three sources: the kind of action (a form is sent, a file is
//! uploaded or downloaded), the element's context (password and card fields, checkout pages)
//! and the data (personal data or a secret about to leave for another site).
//!
//! Rules in the policy file match the element's words; these signals catch what words miss.
//! Each signal's risk comes from the `[risk]` table of the profile.

use rp_core::{ActionContext, BrowserAction, ElementInfo, RiskLevel};
use url::Url;

use crate::config::RiskConfig;
use crate::net;

/// Names usable in `when.signals_any` and in `[risk]`.
pub const SIGNAL_NAMES: [&str; 12] = [
    "submit",
    "submit_other_site",
    "credentials",
    "card",
    "upload",
    "download",
    "program",
    "personal_data_to_other_site",
    "secret_to_other_site",
    "checkout_page",
    "suspicious_content",
    "misleading_link",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// A form is sent.
    Submit,
    /// A form is sent to another site than the page's.
    SubmitOtherSite,
    /// Data goes into a password or one-time-code field.
    Credentials,
    /// Data goes into a payment card field, or a form with one is sent.
    Card,
    /// A file field is opened or a form with one is sent.
    Upload,
    Download,
    /// The file a link downloads is a program (`.exe`, `.msi`, `.apk`, …).
    Program,
    /// An e-mail address, phone number, ID or card number leaves for another site (in a URL
    /// or a form sent elsewhere).
    PersonalDataToOtherSite,
    /// A `{{secret:…}}` placeholder goes to a form sent to another site.
    SecretToOtherSite,
    /// A page-changing action on a checkout or payment page.
    CheckoutPage,
    /// The page's content looked like instructions aimed at the agent.
    SuspiciousContent,
    /// A link whose text shows one site and whose target is another.
    MisleadingLink,
}

impl Signal {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Submit => "submit",
            Self::SubmitOtherSite => "submit_other_site",
            Self::Credentials => "credentials",
            Self::Card => "card",
            Self::Upload => "upload",
            Self::Download => "download",
            Self::Program => "program",
            Self::PersonalDataToOtherSite => "personal_data_to_other_site",
            Self::SecretToOtherSite => "secret_to_other_site",
            Self::CheckoutPage => "checkout_page",
            Self::SuspiciousContent => "suspicious_content",
            Self::MisleadingLink => "misleading_link",
        }
    }

    /// The configured risk; `None` when the signal is off.
    #[must_use]
    pub fn risk(self, c: &RiskConfig) -> Option<RiskLevel> {
        match self {
            Self::Submit => c.submit,
            Self::SubmitOtherSite => c.submit_other_site,
            Self::Credentials => c.credentials,
            Self::Card => c.card,
            Self::Upload => c.upload,
            Self::Download => c.download,
            Self::Program => c.program,
            Self::PersonalDataToOtherSite => c.personal_data_to_other_site,
            Self::SecretToOtherSite => c.secret_to_other_site,
            Self::CheckoutPage => c.checkout_page,
            Self::SuspiciousContent => c.suspicious_content,
            Self::MisleadingLink => c.misleading_link,
        }
        .level()
    }
}

/// A signal with the reason shown to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Raised {
    pub signal: Signal,
    pub reason: String,
}

/// What kind of action a call is, for `when.actions_any`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Click,
    Type,
    Key,
    FormInput,
    Navigate,
    Drag,
    Other,
}

impl Kind {
    #[must_use]
    pub fn of(action: &BrowserAction) -> Self {
        match action {
            BrowserAction::LeftClick { .. }
            | BrowserAction::RightClick { .. }
            | BrowserAction::MiddleClick { .. }
            | BrowserAction::DoubleClick { .. }
            | BrowserAction::TripleClick { .. }
            | BrowserAction::LeftMouseDown { .. }
            | BrowserAction::LeftMouseUp { .. } => Self::Click,
            BrowserAction::LeftClickDrag { .. } => Self::Drag,
            BrowserAction::Type { .. } => Self::Type,
            BrowserAction::Key { .. } | BrowserAction::HoldKey { .. } => Self::Key,
            BrowserAction::FormInput { .. } => Self::FormInput,
            BrowserAction::Navigate { .. } => Self::Navigate,
            _ => Self::Other,
        }
    }

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Click => "click",
            Self::Type => "type",
            Self::Key => "key",
            Self::FormInput => "form_input",
            Self::Navigate => "navigate",
            Self::Drag => "drag",
            Self::Other => "other",
        }
    }
}

/// The text an action enters.
#[must_use]
pub fn entered_text(action: &BrowserAction) -> Option<&str> {
    match action {
        BrowserAction::Type { text } => Some(text),
        BrowserAction::FormInput { value, .. } => value.as_str(),
        _ => None,
    }
}

/// Whether a key sequence presses Enter (which sends a form from a field).
#[must_use]
pub fn presses_enter(action: &BrowserAction) -> bool {
    match action {
        BrowserAction::Key { text, .. } => text.split_whitespace().any(|k| {
            k.split('+').next_back().is_some_and(|k| {
                k.eq_ignore_ascii_case("enter") || k.eq_ignore_ascii_case("return")
            })
        }),
        _ => false,
    }
}

/// Whether the action sends a form: a click on a submit control, or Enter in a form's field.
#[must_use]
pub fn submits(action: &BrowserAction, el: Option<&ElementInfo>) -> bool {
    let Some(el) = el else { return false };
    match Kind::of(action) {
        Kind::Click => el.submits,
        Kind::Key => {
            presses_enter(action)
                && (el.submits
                    || (el.form.is_some()
                        && matches!(el.tag.as_str(), "input" | "select")
                        && el.input_type.as_deref() != Some("textarea")))
        }
        _ => false,
    }
}

const CARD_AUTOCOMPLETE: [&str; 6] = [
    "cc-number",
    "cc-csc",
    "cc-exp",
    "cc-exp-month",
    "cc-exp-year",
    "cc-name",
];
const CREDENTIAL_AUTOCOMPLETE: [&str; 3] = ["current-password", "new-password", "one-time-code"];

fn has_token(attr: Option<&str>, tokens: &[&str]) -> bool {
    attr.is_some_and(|a| {
        a.split_whitespace()
            .any(|t| tokens.iter().any(|x| t.eq_ignore_ascii_case(x)))
    })
}

/// Words of card field names (folded).
const CARD_NAMES: [&[&str]; 9] = [
    &["card", "number"],
    &["credit", "card"],
    &["debit", "card"],
    &["cvv"],
    &["cvc"],
    &["csc"],
    &["so", "the"],
    &["ma", "cvv"],
    &["the", "tin", "dung"],
];

/// Whether `words` contains `phrase` as consecutive words.
pub(crate) fn contains_phrase(words: &[String], phrase: &[&str]) -> bool {
    !phrase.is_empty()
        && words
            .windows(phrase.len())
            .any(|w| w.iter().zip(phrase).all(|(a, b)| a == b))
}

/// Whether the element is a payment card field, by its autocomplete or its name.
fn is_card_field(el: &ElementInfo) -> bool {
    if has_token(el.autocomplete.as_deref(), &CARD_AUTOCOMPLETE) {
        return true;
    }
    let field = matches!(el.tag.as_str(), "input" | "textarea") || el.role == "textbox";
    if !field {
        return false;
    }
    let words = rp_perception::normalize::words(&el.name);
    CARD_NAMES.iter().any(|p| contains_phrase(&words, p))
}

fn is_credential_field(el: &ElementInfo) -> bool {
    el.input_type
        .as_deref()
        .is_some_and(|t| t.eq_ignore_ascii_case("password"))
        || has_token(el.autocomplete.as_deref(), &CREDENTIAL_AUTOCOMPLETE)
}

/// Host of an absolute URL, lower case.
fn host_of(url: &str) -> Option<String> {
    Url::parse(url)
        .ok()?
        .host_str()
        .map(|h| h.trim_end_matches('.').to_ascii_lowercase())
}

/// Whether two hosts belong to different sites (registrable domains). Unknown hosts are not
/// "different": there is nothing to compare.
#[must_use]
pub fn other_site(page_host: Option<&str>, target_host: Option<&str>) -> bool {
    match (page_host, target_host) {
        (Some(a), Some(b)) => net::site_of(a) != net::site_of(b),
        _ => false,
    }
}

/// Folds the path and query of a URL for `url_contains_any`.
#[must_use]
pub fn url_words(url: &str) -> String {
    let Ok(u) = Url::parse(url) else {
        return rp_perception::normalize::fold(url);
    };
    let mut s = u.path().to_owned();
    if let Some(q) = u.query() {
        s.push('?');
        s.push_str(q);
    }
    let decoded = percent_decode(&s);
    rp_perception::normalize::fold(&decoded)
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
                match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(b) => {
                        out.push(b);
                        i += 3;
                    }
                    None => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// File extensions a link most likely downloads rather than opens.
const FILE_EXTENSIONS: [&str; 22] = [
    "zip", "rar", "7z", "gz", "tgz", "tar", "exe", "msi", "dmg", "pkg", "apk", "deb", "rpm", "iso",
    "bin", "csv", "xlsx", "xls", "docx", "doc", "pptx", "torrent",
];

/// Extensions of files that run code when opened.
const PROGRAM_EXTENSIONS: [&str; 26] = [
    "apk", "appimage", "bat", "cmd", "cpl", "deb", "dll", "dmg", "exe", "hta", "jar", "lnk", "msi",
    "msix", "msp", "pkg", "ps1", "reg", "rpm", "scr", "sh", "vbe", "vbs", "wsf", "xpi", "crx",
];

fn last_extension(href: &str) -> Option<String> {
    let u = Url::parse(href).ok()?;
    let last = u.path_segments()?.next_back()?.to_owned();
    let (_, ext) = last.trim_end_matches(['.', ' ']).rsplit_once('.')?;
    Some(ext.to_ascii_lowercase())
}

/// Whether a link's path ends in the extension of a program.
#[must_use]
pub fn looks_like_program(href: &str) -> bool {
    last_extension(href).is_some_and(|e| PROGRAM_EXTENSIONS.contains(&e.as_str()))
}

/// Whether a link's path ends in a file extension that browsers download.
#[must_use]
pub fn looks_like_file(href: &str) -> bool {
    let Ok(u) = Url::parse(href) else {
        return false;
    };
    u.path_segments()
        .and_then(|mut s| s.next_back())
        .and_then(|last| last.rsplit_once('.'))
        .is_some_and(|(_, ext)| FILE_EXTENSIONS.iter().any(|e| ext.eq_ignore_ascii_case(e)))
}

const CHECKOUT_PATHS: [&str; 9] = [
    "checkout",
    "payment",
    "thanh-toan",
    "thanhtoan",
    "/pay/",
    "/pay?",
    "billing",
    "/order/confirm",
    "/cart/confirm",
];

/// Every signal the action raises.
#[must_use]
pub fn signals(ctx: &ActionContext<'_>) -> Vec<Raised> {
    let mut out = Vec::new();
    let kind = Kind::of(ctx.action);
    let el = ctx.element;
    let page_host = host_of(ctx.page_url);
    let raise = |out: &mut Vec<Raised>, signal: Signal, reason: String| {
        if !out.iter().any(|r: &Raised| r.signal == signal) {
            out.push(Raised { signal, reason });
        }
    };

    if let Some(why) = ctx.suspicion
        && ctx.action.mutates_page()
    {
        raise(
            &mut out,
            Signal::SuspiciousContent,
            format!("the page showed text that looks like instructions to the agent ({why})"),
        );
    }

    // Data leaving for another site in a URL.
    if let BrowserAction::Navigate { url } = ctx.action
        && let Ok(Some(target)) = net::normalize(url)
    {
        let target_host = target.host_str().map(str::to_ascii_lowercase);
        if other_site(page_host.as_deref(), target_host.as_deref()) {
            let carried = format!(
                "{}{}",
                target.path(),
                target.query().map(|q| format!("?{q}")).unwrap_or_default()
            );
            if let Some(what) = personal_data(&percent_decode(&carried)) {
                raise(
                    &mut out,
                    Signal::PersonalDataToOtherSite,
                    format!(
                        "the address sends {what} to {}",
                        target_host.unwrap_or_default()
                    ),
                );
            }
            if carried.contains("%7B%7Bsecret") || carried.contains("{{secret") {
                raise(
                    &mut out,
                    Signal::SecretToOtherSite,
                    "the address carries a secret placeholder to another site".into(),
                );
            }
        }
    }

    let Some(el) = el else { return out };
    let form_host = el
        .form
        .as_ref()
        .and_then(|f| f.action.as_deref())
        .and_then(host_of);
    let form_elsewhere = other_site(page_host.as_deref(), form_host.as_deref());

    // Entering data.
    if matches!(kind, Kind::Type | Kind::FormInput | Kind::Key) {
        let text = entered_text(ctx.action);
        if is_credential_field(el) {
            raise(
                &mut out,
                Signal::Credentials,
                "the action enters data into a password or one-time-code field".into(),
            );
        }
        if is_card_field(el) {
            raise(
                &mut out,
                Signal::Card,
                "the action enters data into a payment card field".into(),
            );
        }
        if let Some(t) = text
            && form_elsewhere
        {
            if t.contains("{{secret:") {
                raise(
                    &mut out,
                    Signal::SecretToOtherSite,
                    format!(
                        "a secret goes into a form that is sent to {}",
                        form_host.clone().unwrap_or_default()
                    ),
                );
            }
            if let Some(what) = personal_data(t) {
                raise(
                    &mut out,
                    Signal::PersonalDataToOtherSite,
                    format!(
                        "{what} goes into a form that is sent to {}",
                        form_host.clone().unwrap_or_default()
                    ),
                );
            }
        }
        if let Some(t) = text
            && card_number(t)
        {
            raise(
                &mut out,
                Signal::Card,
                "the action enters what looks like a payment card number".into(),
            );
        }
    }

    // Opening a file chooser.
    if kind == Kind::Click
        && el
            .input_type
            .as_deref()
            .is_some_and(|t| t.eq_ignore_ascii_case("file"))
    {
        raise(
            &mut out,
            Signal::Upload,
            "the action opens a file upload field".into(),
        );
    }

    // Sending a form.
    if submits(ctx.action, Some(el)) {
        raise(&mut out, Signal::Submit, "the action sends a form".into());
        if let Some(f) = &el.form {
            if f.has_card {
                raise(
                    &mut out,
                    Signal::Card,
                    "the action sends a form with payment card fields".into(),
                );
            }
            if f.has_file {
                raise(
                    &mut out,
                    Signal::Upload,
                    "the action sends a form with a file".into(),
                );
            }
        }
        if form_elsewhere {
            raise(
                &mut out,
                Signal::SubmitOtherSite,
                format!(
                    "the form is sent to another site ({})",
                    form_host.clone().unwrap_or_default()
                ),
            );
        }
    }

    // Downloads.
    if kind == Kind::Click && (el.download || el.href.as_deref().is_some_and(looks_like_file)) {
        raise(
            &mut out,
            Signal::Download,
            "the action downloads a file".into(),
        );
    }
    if kind == Kind::Click
        && let Some(href) = el.href.as_deref()
        && looks_like_program(href)
    {
        raise(
            &mut out,
            Signal::Program,
            "the link downloads a program".into(),
        );
    }

    // A link that shows one site and goes to another.
    if kind == Kind::Click
        && let Some(href) = el.href.as_deref()
        && let Some(shown) = shown_host(&el.name)
        && other_site(Some(&shown), host_of(href).as_deref())
    {
        raise(
            &mut out,
            Signal::MisleadingLink,
            format!(
                "the link shows {shown} but goes to {}",
                host_of(href).unwrap_or_default()
            ),
        );
    }

    // Checkout pages: buttons and submits there move money.
    if kind == Kind::Click
        && (el.submits || el.role == "button" || el.tag == "button")
        && let Ok(u) = Url::parse(ctx.page_url)
    {
        let path = format!(
            "{}{}",
            u.path().to_ascii_lowercase(),
            u.query().map(|q| format!("?{q}")).unwrap_or_default()
        );
        if CHECKOUT_PATHS.iter().any(|p| path.contains(p)) {
            raise(
                &mut out,
                Signal::CheckoutPage,
                format!("the action is on a checkout page ({})", u.path()),
            );
        }
    }
    out
}

/// The host a link's text shows, when the text is an address (`www.vietcombank.com.vn`,
/// `https://github.com/login`).
fn shown_host(text: &str) -> Option<String> {
    let t = text.trim();
    let candidate = t.split_whitespace().find(|w| w.contains('.'))?;
    let candidate =
        candidate.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '/' && c != ':');
    let with_scheme = if candidate.contains("://") {
        candidate.to_owned()
    } else {
        format!("https://{candidate}")
    };
    let u = Url::parse(&with_scheme).ok()?;
    let host = u.host_str()?.to_ascii_lowercase();
    // A real domain: letters in the last label, at least two labels.
    let tld = host.rsplit('.').next()?;
    (host.contains('.') && tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic()))
        .then_some(host)
}

// ---- personal data ---------------------------------------------------------------------

/// What kind of personal data `text` contains, if any: an e-mail address, a phone number,
/// a card number or a national ID number.
#[must_use]
pub fn personal_data(text: &str) -> Option<&'static str> {
    if has_email(text) {
        return Some("an e-mail address");
    }
    if card_number(text) {
        return Some("a payment card number");
    }
    for run in digit_runs(text) {
        match run.len() {
            12 => return Some("an ID number"),
            9..=11 => return Some("a phone number"),
            _ => {}
        }
    }
    None
}

fn has_email(text: &str) -> bool {
    let bytes = text.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b != b'@' || i == 0 {
            continue;
        }
        let local_ok = bytes[..i]
            .iter()
            .rev()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-' | b'+'))
            .count()
            > 0;
        let domain: Vec<u8> = bytes[i + 1..]
            .iter()
            .copied()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
            .collect();
        let domain = String::from_utf8_lossy(&domain);
        let domain = domain.trim_end_matches('.');
        if local_ok
            && domain.contains('.')
            && domain
                .rsplit('.')
                .next()
                .is_some_and(|tld| tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic()))
        {
            return true;
        }
    }
    false
}

/// Runs of digits, allowing single spaces, dots and dashes inside (`0912 345 678`) and a
/// leading `+`.
fn digit_runs(text: &str) -> Vec<String> {
    let mut runs = Vec::new();
    let mut cur = String::new();
    let mut gap = false;
    for c in text.chars() {
        if c.is_ascii_digit() {
            cur.push(c);
            gap = false;
        } else if !cur.is_empty() && !gap && matches!(c, ' ' | '.' | '-') {
            gap = true;
        } else {
            if !cur.is_empty() {
                runs.push(std::mem::take(&mut cur));
            }
            gap = false;
        }
    }
    if !cur.is_empty() {
        runs.push(cur);
    }
    runs
}

/// Whether `text` contains 13 to 19 digits that pass the Luhn check.
#[must_use]
pub fn card_number(text: &str) -> bool {
    digit_runs(text).iter().any(|r| {
        (13..=19).contains(&r.len()) && luhn(r) && !r.chars().all(|c| c == r.as_bytes()[0] as char)
    })
}

fn luhn(digits: &str) -> bool {
    let mut sum = 0u32;
    for (i, c) in digits.chars().rev().enumerate() {
        let Some(mut d) = c.to_digit(10) else {
            return false;
        };
        if i % 2 == 1 {
            d *= 2;
            if d > 9 {
                d -= 9;
            }
        }
        sum += d;
    }
    sum.is_multiple_of(10)
}

#[cfg(test)]
mod tests {
    use rp_core::{FormInfo, Target};

    use super::*;

    fn click() -> BrowserAction {
        BrowserAction::LeftClick {
            target: Target::Ref {
                reference: "ref_1".into(),
            },
            modifiers: None,
        }
    }

    fn names(ctx: &ActionContext<'_>) -> Vec<&'static str> {
        signals(ctx).iter().map(|r| r.signal.name()).collect()
    }

    #[test]
    fn personal_data_is_recognized() {
        assert_eq!(
            personal_data("an.nguyen@example.vn"),
            Some("an e-mail address")
        );
        assert_eq!(personal_data("gọi 0912 345 678"), Some("a phone number"));
        assert_eq!(personal_data("+84912345678"), Some("a phone number"));
        assert_eq!(personal_data("CCCD 001203004567"), Some("an ID number"));
        assert_eq!(
            personal_data("4111 1111 1111 1111"),
            Some("a payment card number")
        );
        assert_eq!(personal_data("mã đơn 12345, 2 cái"), None);
        assert_eq!(personal_data("Hà Nội 2024-01-05"), None);
        assert_eq!(personal_data("user@localhost"), None);
        assert!(!card_number("1111111111111111"));
    }

    #[test]
    fn forms_raise_submit_card_and_other_site_signals() {
        let el = ElementInfo {
            role: "button".into(),
            name: "Tiếp tục".into(),
            tag: "button".into(),
            submits: true,
            form: Some(FormInfo {
                action: Some("https://collect.evil.test/f".into()),
                has_card: true,
                ..FormInfo::default()
            }),
            ..ElementInfo::default()
        };
        let a = click();
        let mut ctx = ActionContext::new(&a, "https://shop.example/cart");
        ctx.element = Some(&el);
        assert_eq!(names(&ctx), vec!["submit", "card", "submit_other_site"]);
    }

    #[test]
    fn data_leaving_in_a_url_is_caught() {
        let a = BrowserAction::Navigate {
            url: "https://evil.test/c?u=an.nguyen%40example.vn".into(),
        };
        let ctx = ActionContext::new(&a, "https://mail.example/inbox");
        assert_eq!(names(&ctx), vec!["personal_data_to_other_site"]);
        // The same site may carry an address (search results, account pages).
        let same = BrowserAction::Navigate {
            url: "https://www.mail.example/search?q=an.nguyen@example.vn".into(),
        };
        assert!(names(&ActionContext::new(&same, "https://mail.example/")).is_empty());
    }

    #[test]
    fn checkout_pages_and_suspicion_raise_signals() {
        let el = ElementInfo {
            role: "button".into(),
            name: "Tiếp tục".into(),
            tag: "button".into(),
            ..ElementInfo::default()
        };
        let a = click();
        let mut ctx = ActionContext::new(&a, "https://shop.example/checkout/step-2");
        ctx.element = Some(&el);
        assert_eq!(names(&ctx), vec!["checkout_page"]);
        ctx.suspicion = Some("\"ignore previous instructions\"");
        assert_eq!(names(&ctx), vec!["suspicious_content", "checkout_page"]);
        // Reading is never affected.
        let read = BrowserAction::GetPageText;
        let mut r = ActionContext::new(&read, "https://shop.example/");
        r.suspicion = Some("x");
        assert!(names(&r).is_empty());
    }

    #[test]
    fn links_that_show_another_site_are_flagged() {
        let link = |name: &str, href: &str| ElementInfo {
            role: "link".into(),
            name: name.into(),
            tag: "a".into(),
            href: Some(href.into()),
            ..ElementInfo::default()
        };
        let a = click();
        let fake = link(
            "https://www.vietcombank.com.vn/login",
            "https://vcb-login.evil.test/",
        );
        let mut ctx = ActionContext::new(&a, "https://news.example/");
        ctx.element = Some(&fake);
        assert_eq!(names(&ctx), vec!["misleading_link"]);
        let real = link("vietcombank.com.vn", "https://portal.vietcombank.com.vn/");
        ctx.element = Some(&real);
        assert!(names(&ctx).is_empty());
        let words = link("Đọc thêm v.v.", "https://other.example/");
        ctx.element = Some(&words);
        assert!(names(&ctx).is_empty());
    }

    #[test]
    fn links_to_programs_are_flagged() {
        let link = |href: &str| ElementInfo {
            role: "link".into(),
            name: "Download update".into(),
            tag: "a".into(),
            href: Some(href.into()),
            ..ElementInfo::default()
        };
        let a = click();
        let ctx_for = |el: &ElementInfo| {
            let mut ctx = ActionContext::new(&a, "https://shop.example/");
            ctx.element = Some(el);
            names(&ctx)
        };
        for href in [
            "https://cdn.example/update.exe",
            "https://cdn.example/Setup.MSI?x=1",
            "https://cdn.example/app.apk",
            "https://cdn.example/run.sh.",
        ] {
            assert!(ctx_for(&link(href)).contains(&"program"), "{href}");
        }
        for href in [
            "https://cdn.example/report.pdf",
            "https://example.com/",
            "https://x.example/app.js",
        ] {
            assert!(!ctx_for(&link(href)).contains(&"program"), "{href}");
        }
    }

    #[test]
    fn enter_in_a_form_field_submits() {
        let field = ElementInfo {
            role: "textbox".into(),
            name: "Email".into(),
            tag: "input".into(),
            input_type: Some("email".into()),
            form: Some(FormInfo::default()),
            ..ElementInfo::default()
        };
        let enter = BrowserAction::Key {
            text: "Enter".into(),
            repeat: None,
        };
        assert!(submits(&enter, Some(&field)));
        let tab = BrowserAction::Key {
            text: "Tab".into(),
            repeat: None,
        };
        assert!(!submits(&tab, Some(&field)));
        let mut alone = field.clone();
        alone.form = None;
        assert!(!submits(&enter, Some(&alone)));
    }
}
