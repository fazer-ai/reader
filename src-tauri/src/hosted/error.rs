//! What can go wrong with the hosted voice, as codes the front end
//! translates (`settings.models.hosted.errors.<code>`) and that reads carry
//! in their error text ([`HostedError::read_message`]).

use crate::model_families::remote_config::UiError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostedError {
    /// No answer from the gateway: no connection, DNS, timeout.
    Offline,
    /// Not signed in on this computer.
    SignedOut,
    /// The sign-in stopped working (device revoked, password changed, or
    /// unused for too long): sign in again.
    SessionExpired,
    /// The month's minutes are used up.
    QuotaExceeded,
    /// Checkout refused: the account already has a subscription to manage.
    AlreadySubscribed,
    /// Nothing is for sale on this gateway now.
    BillingUnavailable,
    /// The payment provider did not answer.
    PaymentProvider,
    /// The portal refused: the account never subscribed.
    NoSubscription,
    /// The person closed the sign-in or a newer one replaced it.
    SignInCancelled,
    /// The person refused on the consent page.
    SignInDenied,
    /// The browser never came back within the code's lifetime.
    SignInTimedOut,
    /// The system credential store refused (locked, unavailable).
    Keychain(String),
    /// The gateway answered something unexpected (status code).
    Gateway(u16),
    /// The gateway answered 2xx with a body that does not parse.
    BadResponse,
    /// The hosted voice server is down (the gateway answered 502/503).
    VoiceUnavailable,
    Internal(String),
}

impl HostedError {
    pub fn code(&self) -> &'static str {
        match self {
            HostedError::Offline => "offline",
            HostedError::SignedOut => "signedOut",
            HostedError::SessionExpired => "sessionExpired",
            HostedError::QuotaExceeded => "quotaExceeded",
            HostedError::AlreadySubscribed => "alreadySubscribed",
            HostedError::BillingUnavailable => "billingUnavailable",
            HostedError::PaymentProvider => "paymentProvider",
            HostedError::NoSubscription => "noSubscription",
            HostedError::SignInCancelled => "signInCancelled",
            HostedError::SignInDenied => "signInDenied",
            HostedError::SignInTimedOut => "signInTimedOut",
            HostedError::Keychain(_) => "keychain",
            HostedError::Gateway(_) => "gateway",
            HostedError::BadResponse => "badResponse",
            HostedError::VoiceUnavailable => "voiceUnavailable",
            HostedError::Internal(_) => "internal",
        }
    }

    /// The error text of a read that failed on the hosted voice. The tag
    /// (`[hosted:<code>]`) is what the toast translates; the rest is for the
    /// log.
    pub fn read_message(&self) -> String {
        format!("[hosted:{}] {}", self.code(), self.detail())
    }

    fn detail(&self) -> String {
        match self {
            HostedError::Keychain(detail) | HostedError::Internal(detail) => detail.clone(),
            HostedError::Gateway(status) => format!("gateway returned {status}"),
            other => other.code().to_string(),
        }
    }
}

impl std::fmt::Display for HostedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail())
    }
}

impl From<HostedError> for UiError {
    fn from(error: HostedError) -> Self {
        let ui = UiError::new(error.code());
        match &error {
            HostedError::Gateway(status) => ui.with("status", status),
            HostedError::Keychain(detail) | HostedError::Internal(detail) => {
                ui.with("detail", detail)
            }
            _ => ui,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_messages_carry_a_tag_the_toast_can_find() {
        assert!(HostedError::QuotaExceeded
            .read_message()
            .starts_with("[hosted:quotaExceeded]"));
        assert!(HostedError::SessionExpired
            .read_message()
            .starts_with("[hosted:sessionExpired]"));
        assert!(HostedError::Offline
            .read_message()
            .starts_with("[hosted:offline]"));
    }

    #[test]
    fn ui_errors_keep_their_parameters() {
        let ui: UiError = HostedError::Gateway(418).into();
        assert_eq!(ui.code, "gateway");
        assert_eq!(ui.params.get("status").map(String::as_str), Some("418"));
    }
}
