//! Which Tamma AI engine a seat's runs use (`docs/DESKTOP-CLIENT.md` in tamma-brain,
//! "Choosing the engine").
//!
//! * A **free** seat always uses Lite through the ordinary paths: the edge router sends
//!   `start` and `devices/register` to Lite by the bearer's tier.
//! * A **paid** seat (`pro`, `team`, `enterprise`) uses the full Brain through the ordinary
//!   paths by default, or Lite when the person chose it: then registration and starts go to
//!   `/v1/lite/devices/register` and `/v1/lite/workflows/start`. The DPoP proof binds the
//!   path, so the device key signs the choice, and the router never falls back.
//! * Every later call of a run (`next-step`, `respond`, `events`, ...) uses the ordinary
//!   paths: the router keeps it on the engine that sealed the run token.

use serde::{Deserialize, Serialize};

use crate::protocol::{paths, SeatTier};

/// A Tamma AI engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    /// The full Brain (Elsa cells): every workflow, including `desktop-requirements`.
    #[default]
    Full,
    /// Tamma AI Lite: the reference pack only (`issue-to-pr`, `bugfix-fast`).
    Lite,
}

impl Engine {
    pub const fn as_str(self) -> &'static str {
        match self {
            Engine::Full => "full",
            Engine::Lite => "lite",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "full" => Some(Engine::Full),
            "lite" => Some(Engine::Lite),
            _ => None,
        }
    }
}

/// Where a seat's registration and run starts go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// A free seat: Lite, through the ordinary paths (the router decides by tier).
    FreeSeat,
    /// A paid seat on the full Brain (the default), through the ordinary paths.
    Full,
    /// A paid seat that chose Lite: the `/v1/lite/...` paths.
    ChosenLite,
}

/// First run-token key id Lite seals with (Lite uses 128–255, the full Brain 0–127).
const LITE_MIN_TOKEN_KID: u8 = 128;

impl Route {
    /// The route for `tier` with the paid-seat choice `choice` (ignored for a free seat).
    pub fn for_seat(tier: SeatTier, choice: Engine) -> Self {
        match (tier, choice) {
            (SeatTier::Free, _) => Route::FreeSeat,
            (_, Engine::Full) => Route::Full,
            (_, Engine::Lite) => Route::ChosenLite,
        }
    }

    /// The engine this route reaches.
    pub const fn engine(self) -> Engine {
        match self {
            Route::Full => Engine::Full,
            Route::FreeSeat | Route::ChosenLite => Engine::Lite,
        }
    }

    pub const fn start_path(self) -> &'static str {
        match self {
            Route::ChosenLite => paths::LITE_START,
            Route::FreeSeat | Route::Full => paths::START,
        }
    }

    pub const fn register_path(self) -> &'static str {
        match self {
            Route::ChosenLite => paths::LITE_REGISTER_DEVICE,
            Route::FreeSeat | Route::Full => paths::REGISTER_DEVICE,
        }
    }

    /// Playbook catalog path for this route's engine.
    pub const fn catalog_path(self) -> &'static str {
        match self.engine() {
            Engine::Lite => paths::LITE_CATALOG,
            Engine::Full => paths::CATALOG,
        }
    }

    /// Whether this route registers on Lite's own device registry through the Lite path
    /// (tracked apart from the ordinary registration).
    pub const fn is_chosen_lite(self) -> bool {
        matches!(self, Route::ChosenLite)
    }
}

/// The engine that sealed `run_token` (`v1.` + base64url(kid ‖ nonce ‖ ciphertext)), read the
/// way the edge router reads it; `None` for a token of another shape.
pub fn token_engine(run_token: &str) -> Option<Engine> {
    use base64::Engine as _;
    let head = run_token.strip_prefix("v1.")?.get(..4)?;
    let kid = *base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(head)
        .ok()?
        .first()?;
    Some(if kid >= LITE_MIN_TOKEN_KID {
        Engine::Lite
    } else {
        Engine::Full
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_free_seat_uses_lite_through_the_ordinary_paths_whatever_the_choice() {
        for choice in [Engine::Full, Engine::Lite] {
            let r = Route::for_seat(SeatTier::Free, choice);
            assert_eq!(r, Route::FreeSeat);
            assert_eq!(r.engine(), Engine::Lite);
            assert_eq!(r.start_path(), "/v1/workflows/start");
            assert_eq!(r.register_path(), "/v1/devices/register");
            assert_eq!(r.catalog_path(), "/v1/lite/workflows/catalog");
        }
    }

    #[test]
    fn a_paid_seat_uses_its_choice() {
        for tier in [SeatTier::Pro, SeatTier::Team, SeatTier::Enterprise] {
            let full = Route::for_seat(tier, Engine::Full);
            assert_eq!(full.engine(), Engine::Full);
            assert_eq!(full.start_path(), "/v1/workflows/start");
            assert_eq!(full.register_path(), "/v1/devices/register");
            assert_eq!(full.catalog_path(), "/v1/workflows/catalog");
            let lite = Route::for_seat(tier, Engine::Lite);
            assert_eq!(lite.engine(), Engine::Lite);
            assert_eq!(lite.start_path(), "/v1/lite/workflows/start");
            assert_eq!(lite.register_path(), "/v1/lite/devices/register");
            assert_eq!(lite.catalog_path(), "/v1/lite/workflows/catalog");
        }
    }

    #[test]
    fn the_token_key_id_names_the_engine() {
        use base64::Engine as _;
        let tok = |kid: u8| {
            format!(
                "v1.{}",
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([kid, 7, 7, 7, 7, 7])
            )
        };
        assert_eq!(token_engine(&tok(0)), Some(Engine::Full));
        assert_eq!(token_engine(&tok(127)), Some(Engine::Full));
        assert_eq!(token_engine(&tok(128)), Some(Engine::Lite));
        assert_eq!(token_engine(&tok(255)), Some(Engine::Lite));
        assert_eq!(token_engine("opaque"), None);
        assert_eq!(token_engine("v1."), None);
    }

    #[test]
    fn engines_round_trip() {
        for e in [Engine::Full, Engine::Lite] {
            assert_eq!(Engine::parse(e.as_str()), Some(e));
            assert_eq!(serde_json::to_value(e).unwrap(), e.as_str());
        }
        assert_eq!(Engine::parse("fast"), None);
        assert_eq!(Engine::default(), Engine::Full);
    }
}
