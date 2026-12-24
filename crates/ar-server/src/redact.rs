//! Runtime secret scrubbing for anything this server emits.
//!
//! Defence in depth, Varlock-style: the credential layer is supposed to keep
//! secrets out of responses and logs by construction, and this module is the
//! net under the paths that cannot prove it — an upstream error body relayed
//! into a client envelope, an observability line that quoted a request. The
//! scrubber knows the values the *process* holds (the `AR_KEY_*` family, the
//! two master-key variables, and every resolved provider credential) and
//! replaces exact occurrences with `[REDACTED]` before the bytes leave.
//!
//! Two deliberate narrowings, both fail-safe in the direction of *not*
//! corrupting output:
//!
//! - A candidate shorter than [`MIN_SECRET_LEN`] is never collected. A two-
//!   or three-character "secret" occurs inside ordinary words often enough
//!   that scrubbing it would mangle legitimate text — the false positive is
//!   worse than the miss, because real credentials are never that short.
//! - [`SecretScrubber`]'s own `Debug` prints only the count. A scrubber that
//!   printed its list would be the leak it exists to prevent.

use std::borrow::Cow;

/// The shortest string worth scrubbing.
///
/// Below this, exact-match replacement hits ordinary prose (`"key"`, `"token"`,
/// a two-digit PIN) far more often than it hits a credential, and a scrubber
/// that eats its own error messages is worse than none. Every real credential
/// this server holds — provider keys, the 32-byte masters — is far longer.
const MIN_SECRET_LEN: usize = 12;

/// The marker substituted for every occurrence of a known secret.
pub const REDACTED: &str = "[REDACTED]";

/// A set of known secret values and the replace pass that removes them.
///
/// Collect once at boot ([`SecretScrubber::from_env`] plus the resolved
/// provider keys), share as an `Arc`, and call [`SecretScrubber::scrub`] /
/// [`SecretScrubber::scrub_bytes`] on outbound text. The struct is immutable
/// after construction, so sharing it across request tasks needs no lock.
#[derive(Clone)]
pub struct SecretScrubber {
    secrets: Vec<String>,
}

impl SecretScrubber {
    /// An empty scrubber: nothing is redacted.
    #[must_use]
    pub fn new() -> Self {
        Self {
            secrets: Vec::new(),
        }
    }

    /// Collects the process environment's known-secret variables.
    ///
    /// The `AR_KEY_*` family (per the credential-store convention), plus
    /// `AR_MASTER_KEY` and `AR_HTTP_MASTER_KEY` — the two masters named by the
    /// audit contract. Values shorter than [`MIN_SECRET_LEN`] are skipped by
    /// [`Self::add`], so an unset-or-short variable costs nothing.
    #[must_use]
    pub fn from_env() -> Self {
        let mut scrubber = Self::new();
        for (name, value) in std::env::vars() {
            if name.starts_with("AR_KEY_")
                || name == "AR_MASTER_KEY"
                || name == "AR_HTTP_MASTER_KEY"
            {
                scrubber.add(&value);
            }
        }
        scrubber
    }

    /// Adds one candidate secret, ignoring anything under [`MIN_SECRET_LEN`].
    ///
    /// Public rather than `with_*`-builder-shaped because the boot path adds
    /// secrets from two sources (environment, then resolved provider keys) and
    /// a consuming builder would force an awkward rebind for the second.
    pub fn add(&mut self, secret: &str) {
        if secret.len() < MIN_SECRET_LEN {
            return;
        }
        if self.secrets.iter().any(|known| known == secret) {
            return;
        }
        self.secrets.push(secret.to_owned());
    }

    /// Adds every value in `secrets`, skipping short and duplicate entries.
    pub fn add_all<'a, I>(&mut self, secrets: I)
    where
        I: IntoIterator<Item = &'a str>,
    {
        for secret in secrets {
            self.add(secret);
        }
    }

    /// Replaces every occurrence of a known secret in `text`.
    ///
    /// Borrows when nothing matches, so the common case — an error message
    /// with no credential in it — costs one substring scan per secret and no
    /// allocation.
    #[must_use]
    pub fn scrub<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if self.secrets.is_empty()
            || self
                .secrets
                .iter()
                .all(|secret| !text.contains(secret.as_str()))
        {
            return Cow::Borrowed(text);
        }
        let mut out = text.to_owned();
        for secret in &self.secrets {
            if out.contains(secret.as_str()) {
                out = out.replace(secret.as_str(), REDACTED);
            }
        }
        Cow::Owned(out)
    }

    /// [`Self::scrub`] for a byte string.
    ///
    /// Error bodies are JSON and therefore UTF-8, but the pass is defined on
    /// bytes so a non-UTF-8 upstream payload cannot smuggle a credential past
    /// the scrubber by being unparseable. Non-UTF-8 input is searched at the
    /// byte level with the same exact-match rule.
    #[must_use]
    pub fn scrub_bytes<'a>(&self, bytes: &'a [u8]) -> Cow<'a, [u8]> {
        if self.secrets.is_empty()
            || self
                .secrets
                .iter()
                .all(|secret| !contains(bytes, secret.as_bytes()))
        {
            return Cow::Borrowed(bytes);
        }
        let mut out = bytes.to_vec();
        for secret in &self.secrets {
            out = replace_all(&out, secret.as_bytes(), REDACTED.as_bytes());
        }
        Cow::Owned(out)
    }
}

impl Default for SecretScrubber {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for SecretScrubber {
    /// Count only — never the values. A `Debug` that printed the list would
    /// hand every collected credential to whatever logged the scrubber.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretScrubber")
            .field("secrets", &self.secrets.len())
            .finish()
    }
}

/// `haystack.contains(needle)` for byte strings.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

/// Replaces every occurrence of `needle` in `haystack` with `replacement`.
///
/// A hand-rolled scan rather than a `String` round-trip: the input may not be
/// UTF-8, and the bodies this runs on are bounded (error envelopes, obs
/// lines), so the quadratic worst case of the window scan is bounded by the
/// same ceiling the caller already applies.
fn replace_all(haystack: &[u8], needle: &[u8], replacement: &[u8]) -> Vec<u8> {
    if needle.is_empty() {
        return haystack.to_vec();
    }
    let mut out = Vec::with_capacity(haystack.len());
    let mut i = 0;
    while i + needle.len() <= haystack.len() {
        if &haystack[i..i + needle.len()] == needle {
            out.extend_from_slice(replacement);
            i += needle.len();
        } else {
            out.push(haystack[i]);
            i += 1;
        }
    }
    out.extend_from_slice(&haystack[i..]);
    out
}

#[cfg(test)]
mod tests {
    use super::{MIN_SECRET_LEN, REDACTED, SecretScrubber};

    #[test]
    fn redacts_a_known_secret_inside_text() {
        let scrubber = SecretScrubber::new().with_test_secret();
        let out = scrubber.scrub("upstream said: key sk-abcdefghijklmnop was refused");
        assert_eq!(
            out,
            format!("upstream said: key {REDACTED} was refused")
        );
    }

    #[test]
    fn borrows_when_nothing_matches() {
        let scrubber = SecretScrubber::new().with_test_secret();
        let text = "an ordinary error with no credential in it";
        assert!(matches!(scrubber.scrub(text), std::borrow::Cow::Borrowed(_)));
    }

    #[test]
    fn skips_a_secret_shorter_than_the_floor() {
        let short = "k".repeat(MIN_SECRET_LEN - 1);
        let mut scrubber = SecretScrubber::new();
        scrubber.add(&short);
        let text = format!("the value {short} stays");
        assert_eq!(scrubber.scrub(&text), text);
    }

    #[test]
    fn redacts_inside_json_error_bodies() {
        let scrubber = SecretScrubber::new().with_test_secret();
        let body = br#"{"error":{"message":"bad key sk-abcdefghijklmnop here"}}"#;
        let out = scrubber.scrub_bytes(body);
        let text = String::from_utf8(out.into_owned()).expect("utf8");
        assert!(text.contains(REDACTED));
        assert!(!text.contains("sk-abcdefghijklmnop"));
    }

    #[test]
    fn debug_never_prints_a_secret() {
        let scrubber = SecretScrubber::new().with_test_secret();
        let rendered = format!("{scrubber:?}");
        assert!(!rendered.contains("sk-abcdefghijklmnop"));
        assert!(rendered.contains("SecretScrubber"));
    }

    impl SecretScrubber {
        /// Test-only convenience so each test names its fixture once.
        fn with_test_secret(self) -> Self {
            let mut this = self;
            this.add("sk-abcdefghijklmnop");
            this
        }
    }
}
