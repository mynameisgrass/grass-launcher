use crate::models::{AccountKind, AccountsStore, MinecraftAccount, UiEvent};
use reqwest::Client;
use serde::Deserialize;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc::UnboundedSender;

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Deterministic offline-mode UUID matching Mojang's `OfflinePlayer:<username>` v3 UUID.
pub fn offline_uuid_hex(username: &str) -> String {
    let mut digest = md5::compute(format!("OfflinePlayer:{}", username).as_bytes()).0;
    digest[6] = (digest[6] & 0x0f) | 0x30;
    digest[8] = (digest[8] & 0x3f) | 0x80;
    hex::encode(digest)
}

pub fn new_offline_account(username: &str) -> MinecraftAccount {
    let clean = username.trim();
    let name = if clean.is_empty() { "GrassPlayer" } else { clean };
    let uuid = offline_uuid_hex(name);
    MinecraftAccount {
        id: format!("offline:{}", name.to_lowercase()),
        username: name.to_string(),
        uuid,
        kind: AccountKind::Offline,
        ms_access_token: None,
        ms_refresh_token: None,
        mc_access_token: None,
        mc_expires_at: None,
        skin_url: None,
    }
}

pub fn load_accounts(data_dir: &Path, fallback_username: &str) -> AccountsStore {
    let path = data_dir.join("accounts.json");
    let mut store: AccountsStore = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    if store.accounts.is_empty() {
        let acc = new_offline_account(fallback_username);
        store.active_account_id = Some(acc.id.clone());
        store.accounts.push(acc);
        let _ = save_accounts(data_dir, &store);
    } else if store.active_account_id.is_none()
        || !store
            .accounts
            .iter()
            .any(|a| Some(&a.id) == store.active_account_id.as_ref())
    {
        store.active_account_id = store.accounts.first().map(|a| a.id.clone());
    }
    store
}

pub fn save_accounts(data_dir: &Path, store: &AccountsStore) -> Result<(), String> {
    std::fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
    let json = serde_json::to_string_pretty(store).map_err(|e| e.to_string())?;
    std::fs::write(data_dir.join("accounts.json"), json).map_err(|e| e.to_string())
}

#[derive(Deserialize)]
struct DeviceCodeResp {
    device_code: String,
    user_code: String,
    verification_uri: String,
    expires_in: u64,
    #[serde(default = "default_interval")]
    interval: u64,
    #[serde(default)]
    message: String,
}

fn default_interval() -> u64 {
    5
}

#[derive(Deserialize)]
struct MsTokenResp {
    access_token: Option<String>,
    refresh_token: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

#[derive(Deserialize)]
struct XblResp {
    #[serde(rename = "Token")]
    token: String,
    #[serde(rename = "DisplayClaims")]
    display_claims: serde_json::Value,
}

#[derive(Deserialize)]
struct McAuthResp {
    access_token: String,
    #[serde(default = "default_mc_ttl")]
    expires_in: u64,
}

fn default_mc_ttl() -> u64 {
    86400
}

#[derive(Deserialize)]
struct McProfileResp {
    id: String,
    name: String,
    #[serde(default)]
    skins: Vec<McSkin>,
}

#[derive(Deserialize)]
struct McSkin {
    url: String,
}

pub async fn login_microsoft_device_code(
    client: &Client,
    client_id: &str,
    tx: &UnboundedSender<UiEvent>,
) -> Result<MinecraftAccount, String> {
    let cid = client_id.trim();
    if cid.is_empty() {
        return Err("No Microsoft Azure Client ID configured. Set your Minecraft-approved Azure Client ID in Settings first.".to_string());
    }

    let dc_resp: DeviceCodeResp = client
        .post("https://login.microsoftonline.com/consumers/oauth2/v2.0/devicecode")
        .form(&[
            ("client_id", cid),
            ("scope", "XboxLive.signin offline_access"),
        ])
        .send()
        .await
        .map_err(|e| format!("Microsoft device code request failed: {}", e))?
        .error_for_status()
        .map_err(|e| format!("Microsoft device code HTTP error (check Client ID): {}", e))?
        .json()
        .await
        .map_err(|e| format!("Invalid Microsoft device code JSON: {}", e))?;

    let _ = tx.send(UiEvent::MsaDeviceCode {
        user_code: dc_resp.user_code.clone(),
        verification_uri: dc_resp.verification_uri.clone(),
        expires_in: dc_resp.expires_in,
        message: dc_resp.message.clone(),
    });
    let _ = tx.send(UiEvent::Log(format!(
        "[MSA] Open {} and enter code: {}",
        dc_resp.verification_uri, dc_resp.user_code
    )));

    let poll_secs = dc_resp.interval.max(3);
    let deadline = now_epoch() + dc_resp.expires_in;

    let (ms_access, ms_refresh) = loop {
        if now_epoch() >= deadline {
            return Err("Microsoft login timed out before authorization completed.".to_string());
        }
        tokio::time::sleep(Duration::from_secs(poll_secs)).await;

        let token_resp: MsTokenResp = client
            .post("https://login.microsoftonline.com/consumers/oauth2/v2.0/token")
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("client_id", cid),
                ("device_code", dc_resp.device_code.as_str()),
            ])
            .send()
            .await
            .map_err(|e| format!("Token poll failed: {}", e))?
            .json()
            .await
            .map_err(|e| format!("Token poll parse failed: {}", e))?;

        if let Some(err) = token_resp.error.as_deref() {
            match err {
                "authorization_pending" | "slow_down" => continue,
                "expired_token" => return Err("Device code expired. Please try again.".to_string()),
                other => {
                    let desc = token_resp.error_description.unwrap_or_default();
                    return Err(format!("Microsoft OAuth error ({}): {}", other, desc));
                }
            }
        }

        if let Some(access) = token_resp.access_token {
            break (access, token_resp.refresh_token);
        }
    };

    complete_xbox_mc_chain(client, ms_access, ms_refresh, tx).await
}

pub async fn refresh_microsoft_account_if_needed(
    client: &Client,
    account: &MinecraftAccount,
    client_id: &str,
    tx: &UnboundedSender<UiEvent>,
) -> Result<MinecraftAccount, String> {
    if account.kind == AccountKind::Offline {
        return Ok(account.clone());
    }
    let valid_until = account.mc_expires_at.unwrap_or(0);
    if account.mc_access_token.is_some() && now_epoch() + 300 < valid_until {
        return Ok(account.clone());
    }

    let cid = client_id.trim();
    let refresh_tok = account
        .ms_refresh_token
        .as_deref()
        .ok_or_else(|| "Microsoft token expired and no refresh token exists. Please sign in again.".to_string())?;
    if cid.is_empty() {
        return Err("Cannot refresh Microsoft token without Azure Client ID in Settings.".to_string());
    }

    let _ = tx.send(UiEvent::Log(format!(
        "[MSA] Refreshing Microsoft session for {}...",
        account.username
    )));

    let token_resp: MsTokenResp = client
        .post("https://login.microsoftonline.com/consumers/oauth2/v2.0/token")
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", cid),
            ("refresh_token", refresh_tok),
            ("scope", "XboxLive.signin offline_access"),
        ])
        .send()
        .await
        .map_err(|e| format!("Microsoft refresh failed: {}", e))?
        .json()
        .await
        .map_err(|e| format!("Microsoft refresh parse failed: {}", e))?;

    if let Some(err) = token_resp.error {
        return Err(format!(
            "Microsoft refresh failed ({}): {}",
            err,
            token_resp.error_description.unwrap_or_default()
        ));
    }

    let ms_access = token_resp
        .access_token
        .ok_or_else(|| "Missing access_token in refresh response".to_string())?;
    let next_refresh = token_resp.refresh_token.or_else(|| account.ms_refresh_token.clone());

    complete_xbox_mc_chain(client, ms_access, next_refresh, tx).await
}

async fn complete_xbox_mc_chain(
    client: &Client,
    ms_access: String,
    ms_refresh: Option<String>,
    tx: &UnboundedSender<UiEvent>,
) -> Result<MinecraftAccount, String> {
    let _ = tx.send(UiEvent::Log("[MSA] Authenticating with Xbox Live...".to_string()));
    let xbl_payload = serde_json::json!({
        "Properties": {
            "AuthMethod": "RPS",
            "SiteName": "user.auth.xboxlive.com",
            "RpsTicket": format!("d={}", ms_access),
        },
        "RelyingParty": "http://auth.xboxlive.com",
        "TokenType": "JWT"
    });
    let xbl: XblResp = client
        .post("https://user.auth.xboxlive.com/user/authenticate")
        .header("Accept", "application/json")
        .json(&xbl_payload)
        .send()
        .await
        .map_err(|e| format!("Xbox Live auth failed: {}", e))?
        .error_for_status()
        .map_err(|e| format!("Xbox Live auth HTTP error: {}", e))?
        .json()
        .await
        .map_err(|e| format!("Xbox Live JSON error: {}", e))?;

    let uhs = xbl
        .display_claims
        .get("xui")
        .and_then(|x| x.as_array())
        .and_then(|a| a.first())
        .and_then(|o| o.get("uhs"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Missing Xbox user hash (uhs)".to_string())?
        .to_string();

    let _ = tx.send(UiEvent::Log("[MSA] Authorizing XSTS token...".to_string()));
    let xsts_payload = serde_json::json!({
        "Properties": {
            "SandboxId": "RETAIL",
            "UserTokens": [xbl.token],
        },
        "RelyingParty": "rp://api.minecraftservices.com/",
        "TokenType": "JWT"
    });
    let xsts_http = client
        .post("https://xsts.auth.xboxlive.com/xsts/authorize")
        .header("Accept", "application/json")
        .json(&xsts_payload)
        .send()
        .await
        .map_err(|e| format!("XSTS request failed: {}", e))?;

    if !xsts_http.status().is_success() {
        let body = xsts_http.text().await.unwrap_or_default();
        if body.contains("2148916233") {
            return Err("This Microsoft account does not have an Xbox profile.".to_string());
        }
        if body.contains("2148916238") {
            return Err("Child account requires family consent in Xbox settings.".to_string());
        }
        return Err(format!("XSTS authorization failed: {}", body));
    }

    let xsts: XblResp = xsts_http
        .json()
        .await
        .map_err(|e| format!("XSTS JSON parse failed: {}", e))?;

    let _ = tx.send(UiEvent::Log("[MSA] Logging into Minecraft Services...".to_string()));
    let mc_http = client
        .post("https://api.minecraftservices.com/authentication/login_with_xbox")
        .json(&serde_json::json!({
            "identityToken": format!("XBL3.0 x={};{}", uhs, xsts.token)
        }))
        .send()
        .await
        .map_err(|e| format!("Minecraft auth request failed: {}", e))?;

    if !mc_http.status().is_success() {
        let status = mc_http.status();
        let body = mc_http.text().await.unwrap_or_default();
        return Err(format!(
            "Minecraft login_with_xbox failed ({}): {}. Note: Custom Azure App IDs require Mojang approval.",
            status, body
        ));
    }

    let mc_auth: McAuthResp = mc_http
        .json()
        .await
        .map_err(|e| format!("Minecraft auth JSON failed: {}", e))?;

    let profile: McProfileResp = client
        .get("https://api.minecraftservices.com/minecraft/profile")
        .bearer_auth(&mc_auth.access_token)
        .send()
        .await
        .map_err(|e| format!("Minecraft profile fetch failed: {}", e))?
        .error_for_status()
        .map_err(|e| format!("Account does not own Minecraft Java Edition ({})", e))?
        .json()
        .await
        .map_err(|e| format!("Minecraft profile JSON failed: {}", e))?;

    let skin_url = profile.skins.first().map(|s| s.url.clone());

    Ok(MinecraftAccount {
        id: format!("msa:{}", profile.id),
        username: profile.name,
        uuid: profile.id,
        kind: AccountKind::Microsoft,
        ms_access_token: Some(ms_access),
        ms_refresh_token: ms_refresh,
        mc_access_token: Some(mc_auth.access_token),
        mc_expires_at: Some(now_epoch() + mc_auth.expires_in),
        skin_url,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_uuid_is_deterministic_32_hex() {
        let a = offline_uuid_hex("GrassPlayer");
        let b = offline_uuid_hex("GrassPlayer");
        let c = offline_uuid_hex("OtherPlayer");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.len(), 32);
    }

    #[test]
    fn accounts_store_roundtrip() {
        let dir = std::env::temp_dir().join(format!("grass_acc_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = load_accounts(&dir, "Tester");
        assert_eq!(store.accounts.len(), 1);
        assert_eq!(store.accounts[0].username, "Tester");
        assert_eq!(store.accounts[0].kind, AccountKind::Offline);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
