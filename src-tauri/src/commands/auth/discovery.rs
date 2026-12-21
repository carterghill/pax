use super::*;
use matrix_sdk::ruma::api::client::discovery::get_authorization_server_metadata::v1::{
    AuthorizationServerMetadata, Prompt,
};
use reqwest::Url;
use serde_json::Value;

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Methods {
    homeserver: String,
    server_name: Option<String>,
    password: bool,
    password_signup: bool,
    pax_signup: bool,
    pub(super) sso: bool,
    pub(super) oauth: bool,
    pub(super) oauth_signup: bool,
}

pub(super) fn https(value: &str) -> Result<Url, String> {
    let url = Url::parse(value).map_err(|_| "Enter a valid HTTPS address.")?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return Err("Use an HTTPS address without credentials.".into());
    }
    Ok(url)
}

pub(crate) fn base(value: &str) -> Result<String, String> {
    let url = https(value)?;
    if url.query().is_some() || url.fragment().is_some() {
        return Err("Enter a homeserver address without a query or fragment.".into());
    }
    Ok(url.as_str().trim_end_matches('/').into())
}

async fn resolve(http: &reqwest::Client, input: &str) -> Result<(String, Option<String>), String> {
    let input = input.trim();
    // An explicit base URL (including a configured one) is already a destination.
    if input.contains("://") {
        return Ok((base(input)?, None));
    }
    let domain = if input.starts_with('@') {
        matrix_sdk::ruma::UserId::parse(input)
            .map_err(|_| "Enter a valid Matrix ID.")?
            .server_name()
            .to_string()
    } else {
        input.trim_end_matches('/').to_owned()
    };
    let name = <&matrix_sdk::ruma::ServerName>::try_from(domain.as_str())
        .map_err(|_| "Enter a domain, Matrix ID or HTTPS homeserver URL.")?;
    let direct = base(&format!("https://{name}"))?;
    let well_known = format!("https://{}/.well-known/matrix/client", name.host());
    let response =
        http.get(well_known).send().await.map_err(|_| {
            "Could not check the account domain. Try the full HTTPS homeserver URL."
        })?;
    let home = if response.status().as_u16() == 404 {
        direct
    } else {
        let info: Value = response
            .error_for_status()
            .map_err(|_| "Discovery failed. Try the full HTTPS homeserver URL.")?
            .json()
            .await
            .map_err(|_| "Invalid discovery document. Try the full HTTPS homeserver URL.")?;
        base(
            info["m.homeserver"]["base_url"]
                .as_str()
                .ok_or("Missing homeserver address in discovery document.")?,
        )?
    };
    Ok((home, Some(domain)))
}

fn methods(home: String, login: &Value, metadata: &Value) -> Result<Methods, String> {
    let flows = login["flows"].as_array().into_iter().flatten();
    let sso = flows.clone().find(|f| f["type"] == "m.login.sso");
    let preferred = sso.is_some_and(|f| f["oauth_aware_preferred"] == true);
    let password = !preferred && flows.clone().any(|f| f["type"] == "m.login.password");
    // Use the same metadata validation as the SDK's authorization-code flow.
    let server = serde_json::from_value::<AuthorizationServerMetadata>(metadata.clone())
        .ok()
        .filter(|m| m.validate_urls().is_ok() && m.registration_endpoint.is_some());
    let oauth = server.is_some();
    // OAuth deployments commonly advertise an SSO bridge for older clients.
    let sso = sso.is_some() && !(preferred && oauth);
    if !password && !sso && !oauth {
        return Err(if metadata["issuer"].is_string() {
            "This homeserver needs an OAuth client registration that Pax cannot obtain automatically."
        } else {
            "No supported sign-in method was advertised. Check the server address and try again."
        }.into());
    }
    Ok(Methods {
        homeserver: home,
        server_name: None,
        password,
        password_signup: false,
        pax_signup: false,
        sso,
        oauth,
        oauth_signup: server.is_some_and(|m| m.prompt_values_supported.contains(&Prompt::Create)),
    })
}

async fn document(http: &reqwest::Client, url: String) -> Value {
    let Ok(response) = http.get(url).send().await else {
        return Value::Null;
    };
    if !response.status().is_success() {
        return Value::Null;
    }
    response.json().await.unwrap_or_default()
}

pub(super) async fn advertised(http: &reqwest::Client, home: &str) -> Result<Methods, String> {
    let (login, metadata) = tokio::join!(
        document(http, format!("{home}/_matrix/client/v3/login")),
        document(http, format!("{home}/_matrix/client/v1/auth_metadata")),
    );
    methods(home.to_owned(), &login, &metadata)
}

pub(super) fn destination(home: &str, config: &crate::AuthConfig) -> Result<String, String> {
    let home = base(home)?;
    if let Some(configured) = &config.default_homeserver {
        if base(configured)? != home {
            return Err("Choose the configured homeserver.".into());
        }
    }
    Ok(home)
}

pub(super) fn discovery_http() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .https_only(true)
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::limited(4))
        .build()
        .map_err(|_| "Could not start homeserver discovery.".into())
}

#[tauri::command]
pub async fn discover_homeserver(
    state: State<'_, Arc<AppState>>,
    input: String,
) -> Result<Methods, String> {
    let http = discovery_http()?;
    let cfg = &state.auth_config;
    let (home, domain) =
        resolve(&http, cfg.default_homeserver.as_deref().unwrap_or(&input)).await?;
    let (versions, result) = tokio::join!(
        document(&http, format!("{home}/_matrix/client/versions")),
        advertised(&http, &home),
    );
    if !versions["versions"]
        .as_array()
        .is_some_and(|v| !v.is_empty())
    {
        return Err("Could not reach a Matrix homeserver at this address. Check the address or your connection.".into());
    }
    let mut result = result?;
    if result.password {
        // Matrix has no universal registration capability. Respect explicit denials and
        // let /register negotiate the actual requirements when the user submits.
        let available = http
            .get(format!("{home}/_matrix/client/v3/register/available"))
            .query(&[("username", format!("pax{}", uuid::Uuid::new_v4().simple()))])
            .send();
        let (key, available) = tokio::join!(
            document(&http, format!("{home}/_matrix/key/v2/server")),
            available
        );
        result.password_signup = !available.is_ok_and(|r| r.status().as_u16() == 403);
        result.server_name = cfg
            .default_homeserver
            .as_ref()
            .and(cfg.server_name.clone())
            .or_else(|| key["server_name"].as_str().map(str::to_owned))
            .or(domain)
            .filter(|n| <&matrix_sdk::ruma::ServerName>::try_from(n.as_str()).is_ok());
        result.pax_signup = result.password_signup
            && result.server_name.is_some()
            && pax_auth::ensure_trusted(&home, cfg).is_ok()
            && pax_auth::supports_profiles(&versions);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn filters_machine_flows_and_honors_browser_preference() {
        let mut login =
            json!({"flows":[{"type":"m.login.application_service"},{"type":"m.login.token"}]});
        assert!(methods(String::new(), &login, &Value::Null).is_err());
        login["flows"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type":"m.login.password"}));
        let pw = methods(String::new(), &login, &Value::Null).unwrap();
        assert!(pw.password && !pw.sso && !pw.oauth);
        login["flows"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type":"m.login.sso"}));
        let both = methods(String::new(), &login, &Value::Null).unwrap();
        assert!(both.password && both.sso);
        login["flows"][3]["oauth_aware_preferred"] = json!(true);
        let bridge = methods(String::new(), &login, &Value::Null).unwrap();
        assert!(!bridge.password && bridge.sso);
        let oauth = json!({"issuer":"https://id.org","authorization_endpoint":"https://id.org/a",
            "token_endpoint":"https://id.org/t","registration_endpoint":"https://id.org/r",
            "grant_types_supported":["authorization_code","refresh_token"],"prompt_values_supported":["create"],
            "revocation_endpoint":"https://id.org/revoke","response_types_supported":["code"],
            "response_modes_supported":["query","fragment"],"code_challenge_methods_supported":["S256"]});
        let only = methods(String::new(), &Value::Null, &oauth).unwrap();
        assert!(only.oauth && !only.password && !only.sso);
        let native = methods(String::new(), &login, &oauth).unwrap();
        assert!(!native.password && !native.sso && native.oauth && native.oauth_signup);
    }

    #[test]
    fn rejects_unsafe_destinations() {
        for value in [
            "http://example.org",
            "https://user@example.org",
            "https://example.org/?x",
            "file:///foo",
        ] {
            assert!(base(value).is_err());
        }
        assert_eq!(
            base("https://example.org/matrix/").unwrap(),
            "https://example.org/matrix"
        );
    }
}
