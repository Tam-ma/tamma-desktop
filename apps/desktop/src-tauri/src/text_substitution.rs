//! Text is sent as typed: macOS never turns `"` into `“` or `--` into `—` in the web view.
//!
//! WKWebView rewrites what a person types in any field through the system's text
//! substitutions (smart quotes and dashes, text replacement, spelling correction) unless
//! told otherwise. Commands and code typed into Tamma then reach agents corrupted
//! (`npm run “lint”`). The UI marks its fields `spellcheck="false"`, which WebKit honours;
//! this turns the substitutions off for the whole app as well, so no field (a third-party
//! one, an editable region) is left out.
//!
//! WebKit reads these keys once, when the first web view is created, so [`disable`] runs
//! before the app builds any window. They go in the registration domain: a person who turns
//! a substitution back on (Edit ▸ Substitutions) keeps their choice.

/// WebKit's own defaults keys for each automatic substitution (`TextCheckerMac.mm`).
#[cfg(target_os = "macos")]
pub const WEBKIT_SUBSTITUTION_KEYS: [&str; 4] = [
    "WebAutomaticQuoteSubstitutionEnabled",
    "WebAutomaticDashSubstitutionEnabled",
    "WebAutomaticTextReplacementEnabled",
    "WebAutomaticSpellingCorrectionEnabled",
];

/// Turns WebKit's automatic text substitutions off for this app.
#[cfg(target_os = "macos")]
pub fn disable() {
    use objc2::runtime::AnyObject;
    use objc2_foundation::{NSDictionary, NSNumber, NSString, NSUserDefaults};

    let keys = WEBKIT_SUBSTITUTION_KEYS.map(NSString::from_str);
    let off = NSNumber::numberWithBool(false);
    let key_refs: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
    let values: Vec<&AnyObject> = keys.iter().map(|_| &**off as &AnyObject).collect();
    let defaults = NSDictionary::<NSString, AnyObject>::from_slices(&key_refs, &values);
    // SAFETY: every key is an NSString and every value an NSNumber, as the method expects.
    unsafe { NSUserDefaults::standardUserDefaults().registerDefaults(&defaults) };
}

/// Other platforms' web views take the fields' `spellcheck`/`autocorrect` attributes alone.
#[cfg(not(target_os = "macos"))]
pub fn disable() {}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use objc2_foundation::{NSString, NSUserDefaults};

    #[test]
    fn every_webkit_substitution_reads_off_after_disable() {
        disable();
        let defaults = NSUserDefaults::standardUserDefaults();
        for key in WEBKIT_SUBSTITUTION_KEYS {
            let key = NSString::from_str(key);
            assert!(defaults.objectForKey(&key).is_some(), "{key} is registered");
            assert!(!defaults.boolForKey(&key), "{key} is off");
        }
    }
}
