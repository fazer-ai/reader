//! Speech models a provider has announced it will shut down. A saved server
//! that uses one gets a warning in the settings before the date and, after
//! it, a plain explanation in place of the server's error.
//!
//! OpenAI shuts down tts-1, tts-1-hd and gpt-4o-mini-tts (with its dated
//! snapshots) on 2027-01-06. Its replacement, gpt-realtime-2.1-mini, only
//! works through the Realtime API, not /v1/audio/speech (OpenAI's
//! deprecations page, checked on 2026-11-29). The list is mirrored in
//! src/components/settings/models/retiredModels.ts.

use chrono::NaiveDate;

/// A model that stops working on `shutdown`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetiredModel {
    pub model: String,
    pub shutdown: NaiveDate,
}

/// Host the retired OpenAI models are served from.
const OPENAI_HOST: &str = "api.openai.com";

const OPENAI_RETIRED: &[&str] = &[
    "tts-1",
    "tts-1-hd",
    "gpt-4o-mini-tts",
    "gpt-4o-mini-tts-2025-03-20",
    "gpt-4o-mini-tts-2025-12-15",
];

/// 2027-01-06, the day OpenAI shuts the models down.
pub fn openai_tts_shutdown() -> NaiveDate {
    NaiveDate::from_ymd_opt(2027, 1, 6).expect("valid date")
}

/// The retired model this server uses, if any.
pub fn retired_model(base_url: &str, model: &str) -> Option<RetiredModel> {
    let url = reqwest::Url::parse(base_url.trim()).ok()?;
    // OpenAI's API answers on HTTPS at the default port, under /v1: any
    // other address on that host is not the service that shuts the models
    // down, or is a typo whose error must stay as it is.
    if url.scheme() != "https"
        || url.port_or_known_default() != Some(443)
        || !url.host_str()?.eq_ignore_ascii_case(OPENAI_HOST)
        || !matches!(url.path(), "/v1" | "/v1/")
    {
        return None;
    }
    let model = model.trim();
    OPENAI_RETIRED
        .iter()
        .find(|retired| retired.eq_ignore_ascii_case(model))
        .map(|retired| RetiredModel {
            model: (*retired).to_string(),
            shutdown: openai_tts_shutdown(),
        })
}

/// Whether an error status from the server, on or after the shutdown day,
/// is the shutdown: not an authentication or rate problem, which the person
/// has to fix as usual.
pub fn explains_status(retired: &RetiredModel, status: u16, today: NaiveDate) -> bool {
    today >= retired.shutdown && (400..500).contains(&status) && ![401, 403, 429].contains(&status)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn the_openai_speech_models_are_retired_on_2027_01_06() {
        for model in OPENAI_RETIRED {
            let retired = retired_model("https://api.openai.com/v1", model).unwrap();
            assert_eq!(retired.model, *model);
            assert_eq!(retired.shutdown, day(2027, 1, 6));
        }
        assert_eq!(openai_tts_shutdown(), day(2027, 1, 6));
    }

    #[test]
    fn matches_the_address_and_model_as_typed() {
        assert!(retired_model(" https://API.openai.com/v1/ ", " GPT-4o-mini-TTS ").is_some());
        assert!(retired_model("https://api.openai.com:443/v1", "tts-1").is_some());
    }

    #[test]
    fn other_servers_and_models_are_not_retired() {
        assert_eq!(retired_model("http://127.0.0.1:8880/v1", "tts-1"), None);
        assert_eq!(
            retired_model("https://api.openai.com.evil.example/v1", "tts-1"),
            None
        );
        assert_eq!(
            retired_model("https://api.openai.com/v1", "gpt-4o-mini-tts-x"),
            None
        );
        assert_eq!(retired_model("https://api.openai.com/v1", "kokoro"), None);
        assert_eq!(retired_model("not a url", "tts-1"), None);
    }

    #[test]
    fn only_the_https_api_counts() {
        assert_eq!(retired_model("http://api.openai.com/v1", "tts-1"), None);
        assert_eq!(retired_model("https://api.openai.com/v1/v1", "tts-1"), None);
        assert_eq!(retired_model("https://api.openai.com/", "tts-1"), None);
        assert_eq!(retired_model("https://api.openai.com/v1//", "tts-1"), None);
        assert_eq!(
            retired_model("https://api.openai.com:8443/v1", "tts-1"),
            None
        );
    }

    #[test]
    fn a_rejection_after_the_shutdown_is_explained_as_the_shutdown() {
        let retired = retired_model("https://api.openai.com/v1", "gpt-4o-mini-tts").unwrap();
        for status in [400, 404, 410, 422] {
            assert!(
                explains_status(&retired, status, day(2027, 1, 6)),
                "{status}"
            );
            assert!(
                explains_status(&retired, status, day(2027, 3, 1)),
                "{status}"
            );
        }
    }

    #[test]
    fn before_the_shutdown_or_for_auth_and_limits_the_error_stays() {
        let retired = retired_model("https://api.openai.com/v1", "tts-1").unwrap();
        assert!(!explains_status(&retired, 404, day(2027, 1, 5)));
        for status in [401, 403, 429, 500, 503] {
            assert!(
                !explains_status(&retired, status, day(2027, 2, 1)),
                "{status}"
            );
        }
    }
}
