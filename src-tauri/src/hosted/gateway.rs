//! The gateway's HTTP surface the app uses, one function per route. Every
//! request goes to `<origin>/api/v1/...` with no redirects followed (a
//! redirect could replay a token to another origin) and a short timeout.
//! Bodies of error answers are read only for their `error.code`.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use specta::Type;

use super::HostedError;

/// Requests other than a read: sign-in, balance, billing.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone)]
pub struct Gateway {
    origin: String,
    client: reqwest::Client,
}

/// What a sign-in gives: the long-lived refresh token (one per device) and a
/// first access token.
#[derive(Debug, Clone)]
pub struct Issued {
    pub refresh_token: String,
    pub access_token: String,
    pub expires_in: u64,
    pub device_id: String,
}

#[derive(Debug, Clone)]
pub struct AccessGrant {
    pub access_token: String,
    pub expires_in: u64,
}

/// `GET /usage`, as the app shows it. Fields the gateway adds later are
/// ignored, and the ones an older gateway lacks default to empty.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    #[serde(default)]
    pub plan: Option<UsagePlan>,
    #[serde(default)]
    pub used_seconds: f64,
    #[serde(default)]
    pub limit_seconds: f64,
    #[serde(default)]
    pub plan_seconds: f64,
    /// `paid_plan`, `plan` or `community_credit`: where the limit comes from.
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(default)]
    pub community_credit: Option<CommunityCredit>,
    #[serde(default)]
    pub subscription: Option<Subscription>,
    #[serde(default)]
    pub period_start: Option<String>,
    #[serde(default)]
    pub resets_at: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct UsagePlan {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct CommunityCredit {
    #[serde(default)]
    pub seconds: f64,
    #[serde(default)]
    pub used_seconds: f64,
    /// `active` or `revoked`.
    #[serde(default)]
    pub state: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct Subscription {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub current_period_end: Option<String>,
    #[serde(default)]
    pub cancel_at_period_end: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct Voice {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub language: String,
}

#[derive(Debug, Clone, Deserialize)]
struct Plan {
    id: String,
    #[serde(default)]
    for_sale: bool,
}

#[derive(Deserialize)]
struct List<T> {
    data: Vec<T>,
}

#[derive(Deserialize)]
struct UrlAnswer {
    url: String,
}

#[derive(Deserialize)]
struct ModelEntry {
    id: String,
}

/// An answer that is not 2xx: its status and, when the body says, its code.
#[derive(Debug)]
struct Refused {
    status: u16,
    code: Option<String>,
}

impl Gateway {
    pub fn new(origin: &str) -> Result<Self, HostedError> {
        let url = reqwest::Url::parse(origin).map_err(|e| HostedError::Internal(e.to_string()))?;
        let mut builder = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none());
        if crate::model_families::remote_config::is_loopback(&url) {
            builder = builder.no_proxy();
        }
        let client = builder
            .build()
            .map_err(|e| HostedError::Internal(e.to_string()))?;
        Ok(Self {
            origin: origin.trim_end_matches('/').to_string(),
            client,
        })
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// The OpenAI-compatible base URL reads go to.
    pub fn api_base(&self) -> String {
        format!("{}/api/v1", self.origin)
    }

    fn api(&self, path: &str) -> String {
        format!("{}/api/v1/{path}", self.origin)
    }

    /// The consent page the browser opens for a sign-in.
    pub fn connect_url(
        &self,
        redirect_uri: &str,
        challenge: &str,
        state: &str,
        device_name: &str,
    ) -> String {
        let mut url = reqwest::Url::parse(&format!("{}/connect/reader", self.origin))
            .expect("the origin was checked");
        url.query_pairs_mut()
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("code_challenge", challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", state)
            .append_pair("device_name", device_name);
        url.to_string()
    }

    pub async fn exchange_code(
        &self,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
    ) -> Result<Issued, HostedError> {
        #[derive(Deserialize)]
        struct Answer {
            access_token: String,
            expires_in: u64,
            refresh_token: String,
            device_id: String,
        }
        let answer: Answer = self
            .send_json(
                self.client
                    .post(self.api("auth/token"))
                    .json(&serde_json::json!({
                        "grant_type": "authorization_code",
                        "code": code,
                        "code_verifier": verifier,
                        "redirect_uri": redirect_uri,
                    })),
            )
            .await
            .map_err(|refused| match refused {
                // The code expired, was used, or does not match: start over.
                Ok(Refused { status: 400, .. }) => HostedError::SignInTimedOut,
                Ok(refused) => token_failure(refused),
                Err(e) => e,
            })?;
        Ok(Issued {
            refresh_token: answer.refresh_token,
            access_token: answer.access_token,
            expires_in: answer.expires_in,
            device_id: answer.device_id,
        })
    }

    /// A new access token. `invalid_grant` (device revoked, password
    /// changed, refresh token expired) is [`HostedError::SessionExpired`].
    pub async fn refresh(&self, refresh_token: &str) -> Result<AccessGrant, HostedError> {
        #[derive(Deserialize)]
        struct Answer {
            access_token: String,
            expires_in: u64,
        }
        let answer: Answer = self
            .send_json(
                self.client
                    .post(self.api("auth/token"))
                    .json(&serde_json::json!({
                        "grant_type": "refresh_token",
                        "refresh_token": refresh_token,
                    })),
            )
            .await
            .map_err(|refused| match refused {
                Ok(refused) => token_failure(refused),
                Err(e) => e,
            })?;
        Ok(AccessGrant {
            access_token: answer.access_token,
            expires_in: answer.expires_in,
        })
    }

    pub async fn revoke(&self, refresh_token: &str) -> Result<(), HostedError> {
        let _: serde_json::Value = self
            .send_json(
                self.client
                    .post(self.api("auth/revoke"))
                    .json(&serde_json::json!({ "refresh_token": refresh_token })),
            )
            .await
            .map_err(|refused| match refused {
                Ok(refused) => HostedError::Gateway(refused.status),
                Err(e) => e,
            })?;
        Ok(())
    }

    pub async fn usage(&self, access_token: &str) -> Result<Usage, HostedError> {
        self.send_json(self.client.get(self.api("usage")).bearer_auth(access_token))
            .await
            .map_err(|refused| match refused {
                Ok(refused) => account_failure(refused),
                Err(e) => e,
            })
    }

    /// The Checkout page's URL. When more than one plan is for sale, the
    /// first one the gateway lists (the smallest) is bought. `still_current`
    /// is asked before that second request, after the plans were read: a
    /// session that ended meanwhile opens no Checkout.
    pub async fn checkout(
        &self,
        access_token: &str,
        still_current: impl Fn() -> bool,
    ) -> Result<String, HostedError> {
        match self.checkout_once(access_token, None).await {
            Err(Ok(Refused {
                code: Some(code), ..
            })) if code == "plan_required" => {
                let plan = self
                    .plans()
                    .await?
                    .into_iter()
                    .find(|p| p.for_sale)
                    .ok_or(HostedError::BillingUnavailable)?;
                if !still_current() {
                    return Err(HostedError::SignedOut);
                }
                self.checkout_once(access_token, Some(&plan.id))
                    .await
                    .map_err(|refused| match refused {
                        Ok(refused) => billing_failure(refused),
                        Err(e) => e,
                    })
            }
            other => other.map_err(|refused| match refused {
                Ok(refused) => billing_failure(refused),
                Err(e) => e,
            }),
        }
    }

    async fn checkout_once(
        &self,
        access_token: &str,
        plan_id: Option<&str>,
    ) -> Result<String, Result<Refused, HostedError>> {
        let body = match plan_id {
            Some(id) => serde_json::json!({ "plan_id": id }),
            None => serde_json::json!({}),
        };
        let answer: UrlAnswer = self
            .send_json(
                self.client
                    .post(self.api("billing/checkout"))
                    .bearer_auth(access_token)
                    .json(&body),
            )
            .await?;
        Ok(answer.url)
    }

    /// The Stripe Customer Portal of the account.
    pub async fn portal(&self, access_token: &str) -> Result<String, HostedError> {
        let answer: UrlAnswer = self
            .send_json(
                self.client
                    .post(self.api("billing/portal"))
                    .bearer_auth(access_token)
                    .json(&serde_json::json!({})),
            )
            .await
            .map_err(|refused| match refused {
                Ok(refused) => billing_failure(refused),
                Err(e) => e,
            })?;
        Ok(answer.url)
    }

    /// Asks the gateway to read the subscription from Stripe again, after
    /// the person comes back from Checkout or the portal.
    pub async fn refresh_billing(&self, access_token: &str) -> Result<(), HostedError> {
        let _: serde_json::Value = self
            .send_json(
                self.client
                    .post(self.api("billing/refresh"))
                    .bearer_auth(access_token)
                    .json(&serde_json::json!({})),
            )
            .await
            .map_err(|refused| match refused {
                Ok(refused) => billing_failure(refused),
                Err(e) => e,
            })?;
        Ok(())
    }

    pub async fn voices(&self) -> Result<Vec<Voice>, HostedError> {
        let list: List<Voice> = self
            .send_json(self.client.get(self.api("voices")))
            .await
            .map_err(public_failure)?;
        Ok(list.data)
    }

    async fn plans(&self) -> Result<Vec<Plan>, HostedError> {
        let list: List<Plan> = self
            .send_json(self.client.get(self.api("plans")))
            .await
            .map_err(public_failure)?;
        Ok(list.data)
    }

    /// The model id reads send (the gateway lists exactly one).
    pub async fn model_id(&self) -> Result<String, HostedError> {
        let list: List<ModelEntry> = self
            .send_json(self.client.get(self.api("models")))
            .await
            .map_err(public_failure)?;
        list.data
            .into_iter()
            .next()
            .map(|m| m.id)
            .ok_or(HostedError::BadResponse)
    }

    /// Sends `request` and parses a 2xx JSON body. `Err(Ok(_))` is an answer
    /// that is not 2xx, `Err(Err(_))` no usable answer at all.
    async fn send_json<T: serde::de::DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<T, Result<Refused, HostedError>> {
        let response = request
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|e| Err(network_failure(&e)))?;
        let status = response.status();
        if !status.is_success() {
            let code = response
                .json::<serde_json::Value>()
                .await
                .ok()
                .and_then(|body| error_code(&body));
            return Err(Ok(Refused {
                status: status.as_u16(),
                code,
            }));
        }
        response
            .json::<T>()
            .await
            .map_err(|_| Err(HostedError::BadResponse))
    }
}

/// `error.code` (the app routes, OpenAI's shape), `code` (the site's shape)
/// or `error` as a string (OAuth's).
fn error_code(body: &serde_json::Value) -> Option<String> {
    body.pointer("/error/code")
        .or_else(|| body.get("code"))
        .or_else(|| body.get("error").filter(|e| e.is_string()))
        .and_then(|c| c.as_str())
        .map(str::to_string)
}

fn network_failure(_error: &reqwest::Error) -> HostedError {
    // Connection refused, DNS, TLS, timeout: from here they all mean the
    // gateway could not be reached. The error is not logged with its URL.
    HostedError::Offline
}

fn token_failure(refused: Refused) -> HostedError {
    match (refused.status, refused.code.as_deref()) {
        (400, Some("invalid_grant")) | (401, _) => HostedError::SessionExpired,
        (status, _) => HostedError::Gateway(status),
    }
}

fn account_failure(refused: Refused) -> HostedError {
    match (refused.status, refused.code.as_deref()) {
        (401, _) => HostedError::SessionExpired,
        (402, _) | (_, Some("quota_exceeded")) => HostedError::QuotaExceeded,
        (status, _) => HostedError::Gateway(status),
    }
}

fn billing_failure(refused: Refused) -> HostedError {
    match (refused.status, refused.code.as_deref()) {
        (401, _) => HostedError::SessionExpired,
        (_, Some("already_subscribed")) => HostedError::AlreadySubscribed,
        (_, Some("no_customer")) => HostedError::NoSubscription,
        (_, Some("stripe_error")) => HostedError::PaymentProvider,
        (_, Some("not_configured" | "mode_mismatch" | "plan_not_for_sale" | "plan_required")) => {
            HostedError::BillingUnavailable
        }
        // A gateway without billing routes yet.
        (404, _) => HostedError::BillingUnavailable,
        (status, _) => HostedError::Gateway(status),
    }
}

fn public_failure(refused: Result<Refused, HostedError>) -> HostedError {
    match refused {
        Ok(refused) => HostedError::Gateway(refused.status),
        Err(e) => e,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hosted::test_server::{Reply, TestServer};
    use serde_json::json;

    fn gateway(server: &TestServer) -> Gateway {
        Gateway::new(&server.origin).unwrap()
    }

    #[test]
    fn connect_url_carries_the_pkce_parameters() {
        let gw = Gateway::new("https://reader.fazer.ai").unwrap();
        let url = gw.connect_url(
            "http://127.0.0.1:5555/callback",
            "chal",
            "st&x",
            "Mac de Ana",
        );
        let parsed = reqwest::Url::parse(&url).unwrap();
        assert_eq!(parsed.path(), "/connect/reader");
        let pairs: std::collections::HashMap<_, _> = parsed.query_pairs().into_owned().collect();
        assert_eq!(pairs["redirect_uri"], "http://127.0.0.1:5555/callback");
        assert_eq!(pairs["code_challenge"], "chal");
        assert_eq!(pairs["code_challenge_method"], "S256");
        assert_eq!(pairs["state"], "st&x");
        assert_eq!(pairs["device_name"], "Mac de Ana");
        assert_eq!(gw.api_base(), "https://reader.fazer.ai/api/v1");
    }

    #[tokio::test]
    async fn exchanges_a_code_for_tokens() {
        let server = TestServer::start(|_| {
            Reply::json(
                200,
                json!({"access_token":"at","token_type":"Bearer","expires_in":900,
                       "refresh_token":"rdr_rt_x","device_id":"7"}),
            )
        });
        let issued = gateway(&server)
            .exchange_code("c", "v", "http://127.0.0.1:1/callback")
            .await
            .unwrap();
        assert_eq!(issued.refresh_token, "rdr_rt_x");
        assert_eq!(issued.device_id, "7");
        let request = &server.recorded()[0];
        assert_eq!(request.path, "/api/v1/auth/token");
        let body: serde_json::Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(body["grant_type"], "authorization_code");
        assert_eq!(body["code_verifier"], "v");
    }

    #[tokio::test]
    async fn an_invalid_grant_on_refresh_is_an_expired_session() {
        let server = TestServer::start(|_| Reply::json(400, json!({"error":"invalid_grant"})));
        let err = gateway(&server).refresh("rdr_rt_x").await.unwrap_err();
        assert_eq!(err, HostedError::SessionExpired);
    }

    #[tokio::test]
    async fn usage_parses_the_counter_with_its_origin() {
        let server = TestServer::start(|r| {
            assert_eq!(r.header("authorization"), Some("Bearer at"));
            Reply::json(
                200,
                json!({"plan":{"id":"1","name":"Mensal","includesPreprocess":false},
                       "usedSeconds":90.5,"limitSeconds":3600,"planSeconds":3600,
                       "origin":"paid_plan",
                       "subscription":{"status":"active","currentPeriodEnd":"2026-12-29T00:00:00.000Z","cancelAtPeriodEnd":false},
                       "communityCredit":{"seconds":1800,"usedSeconds":0,"state":"active"},
                       "characters":10,"requests":1,
                       "periodStart":"2026-11-29T00:00:00.000Z","resetsAt":"2026-12-29T00:00:00.000Z"}),
            )
        });
        let usage = gateway(&server).usage("at").await.unwrap();
        assert_eq!(usage.used_seconds, 90.5);
        assert_eq!(usage.limit_seconds, 3600.0);
        assert_eq!(usage.origin.as_deref(), Some("paid_plan"));
        assert_eq!(usage.subscription.unwrap().status, "active");
        assert_eq!(usage.community_credit.unwrap().seconds, 1800.0);
        assert_eq!(usage.plan.unwrap().name, "Mensal");
    }

    #[tokio::test]
    async fn usage_from_a_gateway_without_billing_still_parses() {
        let server = TestServer::start(|_| {
            Reply::json(
                200,
                json!({"plan":null,"usedSeconds":0,"limitSeconds":0,"characters":0,
                       "requests":0,"periodStart":"x","resetsAt":"y"}),
            )
        });
        let usage = gateway(&server).usage("at").await.unwrap();
        assert_eq!(usage.origin, None);
        assert_eq!(usage.subscription, None);
    }

    #[tokio::test]
    async fn a_401_on_an_account_route_is_an_expired_session() {
        let server = TestServer::start(|_| {
            Reply::json(
                401,
                json!({"error":{"code":"invalid_token","type":"x","message":"m"}}),
            )
        });
        assert_eq!(
            gateway(&server).usage("old").await.unwrap_err(),
            HostedError::SessionExpired
        );
    }

    #[tokio::test]
    async fn checkout_answers_the_url_and_picks_a_plan_when_asked() {
        let server = TestServer::start(|r| match r.path.as_str() {
            "/api/v1/plans" => Reply::json(
                200,
                json!({"object":"list","data":[
                    {"id":"1","name":"a","monthly_seconds":1,"for_sale":false},
                    {"id":"2","name":"b","monthly_seconds":2,"for_sale":true}]}),
            ),
            _ if r.body.contains("\"plan_id\":\"2\"") => {
                Reply::json(200, json!({"url":"https://checkout.stripe.com/c/pay/x"}))
            }
            _ => Reply::json(
                400,
                json!({"error":{"code":"plan_required","type":"x","message":"m"}}),
            ),
        });
        let url = gateway(&server).checkout("at", || true).await.unwrap();
        assert_eq!(url, "https://checkout.stripe.com/c/pay/x");
        assert_eq!(
            server.paths(),
            vec![
                "POST /api/v1/billing/checkout",
                "GET /api/v1/plans",
                "POST /api/v1/billing/checkout"
            ]
        );
    }

    #[tokio::test]
    async fn a_session_that_ended_while_plans_were_read_opens_no_checkout() {
        let server = TestServer::start(|r| match r.path.as_str() {
            "/api/v1/plans" => Reply::json(
                200,
                json!({"object":"list","data":[{"id":"2","name":"b","monthly_seconds":2,"for_sale":true}]}),
            ),
            _ => Reply::json(
                400,
                json!({"error":{"code":"plan_required","type":"x","message":"m"}}),
            ),
        });
        let err = gateway(&server).checkout("at", || false).await.unwrap_err();
        assert_eq!(err, HostedError::SignedOut);
        let checkouts = server
            .paths()
            .into_iter()
            .filter(|p| p == "POST /api/v1/billing/checkout")
            .count();
        assert_eq!(checkouts, 1);
    }

    #[tokio::test]
    async fn billing_refusals_map_to_clear_errors() {
        for (status, code, expected) in [
            (409, "already_subscribed", HostedError::AlreadySubscribed),
            (503, "not_configured", HostedError::BillingUnavailable),
            (503, "mode_mismatch", HostedError::BillingUnavailable),
            (404, "plan_not_for_sale", HostedError::BillingUnavailable),
            (502, "stripe_error", HostedError::PaymentProvider),
            (404, "no_customer", HostedError::NoSubscription),
        ] {
            let server = TestServer::start(move |_| {
                Reply::json(
                    status,
                    json!({"error":{"code":code,"type":"x","message":"m"}}),
                )
            });
            let gw = gateway(&server);
            let err = if code == "no_customer" {
                gw.portal("at").await.unwrap_err()
            } else {
                gw.checkout("at", || true).await.unwrap_err()
            };
            assert_eq!(err, expected, "{code}");
        }
    }

    #[tokio::test]
    async fn a_gateway_without_billing_routes_is_billing_unavailable() {
        let server = TestServer::start(|_| Reply::json(404, json!({"error":"Not found"})));
        assert_eq!(
            gateway(&server).checkout("at", || true).await.unwrap_err(),
            HostedError::BillingUnavailable
        );
    }

    #[tokio::test]
    async fn an_unreachable_gateway_is_offline() {
        // A port nothing listens on.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let gw = Gateway::new(&format!("http://127.0.0.1:{port}")).unwrap();
        assert_eq!(gw.usage("at").await.unwrap_err(), HostedError::Offline);
        assert_eq!(gw.voices().await.unwrap_err(), HostedError::Offline);
    }

    #[tokio::test]
    async fn redirects_are_not_followed() {
        let server = TestServer::start(|_| Reply::bytes(307, "text/plain", Vec::new()));
        assert_eq!(
            gateway(&server).usage("at").await.unwrap_err(),
            HostedError::Gateway(307)
        );
        assert_eq!(server.recorded().len(), 1);
    }

    #[tokio::test]
    async fn lists_voices_and_the_model() {
        let server = TestServer::start(|r| match r.path.as_str() {
            "/api/v1/voices" => Reply::json(
                200,
                json!({"object":"list","data":[{"id":"ryan","name":"Ryan","language":"pt-BR"}]}),
            ),
            _ => Reply::json(200, json!({"object":"list","data":[{"id":"qwen3-tts"}]})),
        });
        let gw = gateway(&server);
        assert_eq!(gw.voices().await.unwrap()[0].id, "ryan");
        assert_eq!(gw.model_id().await.unwrap(), "qwen3-tts");
    }
}
