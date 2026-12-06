use std::{path::Path, time::Duration};

use anyhow::{Context, Error, anyhow};
use bitreq::{Proxy, Url};
use cln_plugin::Plugin;
use cln_rpc::{
    ClnRpc,
    model::{requests::DecodeRequest, responses::DecodeType},
    primitives::Amount,
};
use serde::de::DeserializeOwned;
use serde_json::Map;

use crate::structs::{Config, LnurlpCallback, LnurlpConfig, PluginState};

const MAX_LNURL_BODY_SIZE: usize = 1024 * 1024;
const MAX_LNURL_REDIRECTS: usize = 10;

fn parse_lnurl_json<T: DeserializeOwned>(body: &[u8], context: &str) -> Result<T, Error> {
    let val: serde_json::Value =
        serde_json::from_slice(body).with_context(|| context.to_owned())?;
    if val
        .get("status")
        .and_then(|s| s.as_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("error"))
    {
        let reason = val
            .get("reason")
            .and_then(|r| r.as_str())
            .unwrap_or("unknown error");
        return Err(anyhow!("LNURL server error: {reason}"));
    }
    serde_json::from_value(val).with_context(|| context.to_owned())
}

fn is_onion_url(url: &bitreq::Url) -> bool {
    let host = url.base_url().trim_end_matches('.').to_ascii_lowercase();
    host.len() > ".onion".len() && host.ends_with(".onion")
}

fn proxy_for_url<'a>(config: &'a Config, url: &bitreq::Url) -> Result<Option<&'a Proxy>, Error> {
    if is_onion_url(url) {
        let proxy = config.tor_proxy.as_ref().ok_or_else(|| {
            anyhow!("LNURL: cannot fetch .onion URL without a configured CLN proxy")
        })?;
        Ok(Some(proxy))
    } else if config.always_use_proxy {
        Ok(config.tor_proxy.as_ref())
    } else {
        Ok(None)
    }
}

fn is_lud01_url(url: &bitreq::Url) -> bool {
    let scheme = url.scheme();
    if scheme == "https" {
        return true;
    }
    if scheme != "http" {
        return false;
    }
    let host = url.base_url();
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == "localhost" || host == "127.0.0.1" || host == "[::1]" || is_onion_url(url)
}

pub async fn try_fetch_lnurl(
    config: &Config,
    lnaddress: Option<&str>,
    config_url: String,
    amount_msat: Amount,
    message: Option<String>,
) -> Result<LnurlpCallback, Error> {
    let parsed_config_url = Url::parse(&config_url)?;
    let mut request_config = bitreq::get(config_url)
        .with_timeout(Duration::from_secs(30))
        .with_max_body_size(MAX_LNURL_BODY_SIZE)
        .with_max_redirects(MAX_LNURL_REDIRECTS);
    if let Some(proxy) = proxy_for_url(config, &parsed_config_url)? {
        request_config = request_config.with_proxy(proxy.clone());
    }
    let lnurlp_config_raw = match request_config.send_async().await {
        Ok(o) => o,
        Err(e) => {
            log::warn!("LNURL: failed to fetch lnurl config: {e:?}");
            return Err(anyhow!(e));
        }
    };
    let final_config_url = Url::parse(&lnurlp_config_raw.url)?;
    if !is_lud01_url(&final_config_url) {
        return Err(anyhow!(
            "LNURL redirected to non-LUD-01 URL: {}",
            lnurlp_config_raw.url
        ));
    }
    if lnurlp_config_raw.status_code < 200 || lnurlp_config_raw.status_code > 299 {
        return Err(anyhow!(
            "LNURL: got bad status for lnurl config: {}",
            lnurlp_config_raw.status_code
        ));
    }
    log::debug!("lnurl config: {lnurlp_config_raw:?}");
    let lnurlp_config: LnurlpConfig = parse_lnurl_json(
        lnurlp_config_raw.as_bytes(),
        "Not a valid LNURL config response",
    )?;

    validate_lnurl_config(&lnurlp_config, amount_msat, lnaddress, config.strict_lnurl)?;

    let mut callback_url = bitreq::Url::parse(&lnurlp_config.callback)?;
    if !is_lud01_url(&callback_url) {
        return Err(anyhow!(
            "LNURL callback must be an https:// clearnet link or an http:// onion link, got {}",
            lnurlp_config.callback
        ));
    }
    {
        callback_url.append_query_params([("amount", amount_msat.msat().to_string().as_str())]);
        if let Some(msg) = message {
            let comment_length = lnurlp_config
                .comment_allowed
                .filter(|&len| len > 0)
                .ok_or_else(|| anyhow!("LNURL: message not supported for this address!"))?;
            if comment_length >= msg.chars().count() as u64 {
                callback_url.append_query_params([("comment", msg.as_str())]);
            } else {
                return Err(anyhow!(
                    "LNURL: message too long for this address! {}>{}",
                    msg.chars().count(),
                    comment_length
                ));
            }
        }
    }

    let mut request_callback = bitreq::get(callback_url.as_str())
        .with_timeout(Duration::from_secs(30))
        .with_max_body_size(MAX_LNURL_BODY_SIZE)
        .with_max_redirects(MAX_LNURL_REDIRECTS);
    if let Some(proxy) = proxy_for_url(config, &callback_url)? {
        request_callback = request_callback.with_proxy(proxy.clone());
    }
    let callback_response_raw = request_callback.send_async().await?;
    let final_callback_url = Url::parse(&callback_response_raw.url)?;
    if !is_lud01_url(&final_callback_url) {
        return Err(anyhow!(
            "LNURL callback redirected to non-LUD-01 URL: {}",
            callback_response_raw.url
        ));
    }
    if callback_response_raw.status_code < 200 || callback_response_raw.status_code > 299 {
        return Err(anyhow!(
            "LNURL: got bad status for invoice: {}",
            callback_response_raw.status_code
        ));
    }
    let callback_response: LnurlpCallback = parse_lnurl_json(
        callback_response_raw.as_bytes(),
        "Not a valid LNURL callback response",
    )?;
    Ok(callback_response)
}

pub async fn process_lnurl_invoice(
    plugin: Plugin<PluginState>,
    invstring_name: &str,
    callback_response: LnurlpCallback,
    amount_msat: Amount,
    params: &mut Map<String, serde_json::Value>,
) -> Result<(), Error> {
    let mut rpc = ClnRpc::new(
        Path::new(&plugin.configuration().lightning_dir).join(plugin.configuration().rpc_file),
    )
    .await?;

    let invoice_decoded = rpc
        .call_typed(&DecodeRequest {
            string: callback_response.pr.clone(),
        })
        .await?;
    if !invoice_decoded.valid || invoice_decoded.item_type != DecodeType::BOLT11_INVOICE {
        return Err(anyhow!(
            "Lnurl: callback did not return a valid bolt11 invoice"
        ));
    }
    let Some(invoice_amount_msat) = invoice_decoded.amount_msat else {
        return Err(anyhow!("Lnurl: callback invoice has no amount"));
    };
    if invoice_amount_msat != amount_msat {
        return Err(anyhow!(
            "Lnurl: wrong amount in invoice: {}!={}",
            invoice_amount_msat.msat(),
            amount_msat.msat()
        ));
    }

    params.remove("amount_msat");
    *params.get_mut(invstring_name).unwrap() = serde_json::Value::String(callback_response.pr);
    Ok(())
}

fn validate_lnurl_config(
    lnurl_config: &LnurlpConfig,
    amount_msat: Amount,
    lnaddress: Option<&str>,
    strict_lnurl: bool,
) -> Result<(), Error> {
    if !lnurl_config.tag.eq_ignore_ascii_case("payRequest") {
        return Err(anyhow!(
            "LNURL config is not for a payRequest: {}",
            lnurl_config.tag
        ));
    }

    if lnurl_config.min_sendable > lnurl_config.max_sendable {
        return Err(anyhow!(
            "minSendable {} cannot be more than maxSendable {}",
            lnurl_config.min_sendable,
            lnurl_config.max_sendable
        ));
    }

    if amount_msat.msat() < lnurl_config.min_sendable {
        return Err(anyhow!(
            "Amount is below minimum sendable! {}<{}",
            amount_msat.msat(),
            lnurl_config.min_sendable
        ));
    }
    if amount_msat.msat() > lnurl_config.max_sendable {
        return Err(anyhow!(
            "Amount is above maximum sendable! {}>{}",
            amount_msat.msat(),
            lnurl_config.max_sendable
        ));
    }
    if let Some(lnaddr) = lnaddress {
        let metadata_json: serde_json::Value = serde_json::from_str(&lnurl_config.metadata)?;
        let mut lnaddress_found = false;
        let serde_json::Value::Array(metadata_outer_array) = metadata_json else {
            return Err(anyhow!("metadata not an array!: {}", lnurl_config.metadata));
        };

        for meta in metadata_outer_array {
            let serde_json::Value::Array(metadata_inner_array) = meta else {
                return Err(anyhow!("inner metadata not an array!: {meta}"));
            };
            let mut inner = metadata_inner_array.into_iter();
            let data_type = inner
                .next()
                .ok_or(anyhow!("inner metadata array is empty!"))?
                .as_str()
                .ok_or(anyhow!("inner metadata identifier is not a string:"))?
                .to_owned();
            let data = inner
                .next()
                .ok_or(anyhow!("inner metadata array has no data!"))?;
            if data_type.eq_ignore_ascii_case("text/identifier")
                || data_type.eq_ignore_ascii_case("text/email")
            {
                let data = data
                    .as_str()
                    .ok_or(anyhow!("inner metadata content is not a string:"))?;
                if data.eq_ignore_ascii_case(lnaddr) {
                    lnaddress_found = true;
                }
            }
        }

        // Quite a few servers in the wild are not including the text/identifier or text/email data..
        if !lnaddress_found {
            if strict_lnurl {
                return Err(anyhow!(
                    "Strict mode: Lnaddress not found in metadata!: {}",
                    lnurl_config.metadata
                ));
            }
            log::info!(
                "Lnaddress not found in metadata, please report to lnaddress \
            service provider they are violating the spec in LUD-16"
            );
        }
    }

    Ok(())
}

pub async fn resolve_lnurl(
    plugin: Plugin<PluginState>,
    invstring_name: &str,
    invstring: &str,
    lnaddress: Option<&str>,
    amount_msat: Amount,
    message: Option<String>,
    params: &mut Map<String, serde_json::Value>,
) -> Result<(), Error> {
    let (hrp, config_url_bytes) = bech32::decode(invstring)?;
    if !hrp.as_str().eq_ignore_ascii_case("lnurl") {
        return Err(anyhow!("Invalid LNURL HRP: {hrp}"));
    }
    let config_url = String::from_utf8(config_url_bytes)?;
    log::debug!("lnurl hrp:{hrp} url:{config_url}");

    let parsed = Url::parse(&config_url)?;
    if !is_lud01_url(&parsed) {
        return Err(anyhow!(
            "LNURL must be an https:// clearnet link or an http:// onion link, got {config_url}"
        ));
    }

    let config = plugin.state().config.lock().clone();

    let lnurlp_callback =
        try_fetch_lnurl(&config, lnaddress, config_url, amount_msat, message).await?;

    process_lnurl_invoice(plugin, invstring_name, lnurlp_callback, amount_msat, params).await
}

#[cfg(test)]
mod tests {
    use super::{is_lud01_url, parse_lnurl_json, proxy_for_url};
    use crate::structs::{Config, LnurlpCallback};

    #[test]
    fn test_proxy_for_url() {
        let proxy = bitreq::Proxy::new_socks5("socks5h://127.0.0.1:9050").unwrap();
        let clearnet = bitreq::Url::parse("https://service.com/.well-known/lnurlp/u").unwrap();
        let onion =
            bitreq::Url::parse("http://abcdefghijklmnop.onion/.well-known/lnurlp/u").unwrap();

        // Hybrid node: proxy configured, always_use_proxy=false
        let hybrid = Config {
            tor_proxy: Some(proxy.clone()),
            always_use_proxy: false,
            ..Config::default()
        };
        assert!(proxy_for_url(&hybrid, &clearnet).unwrap().is_none());
        assert_eq!(proxy_for_url(&hybrid, &onion).unwrap(), Some(&proxy));

        // Tor-only node: proxy configured, always_use_proxy=true
        let tor_only = Config {
            tor_proxy: Some(proxy.clone()),
            always_use_proxy: true,
            ..Config::default()
        };
        assert_eq!(proxy_for_url(&tor_only, &clearnet).unwrap(), Some(&proxy));
        assert_eq!(proxy_for_url(&tor_only, &onion).unwrap(), Some(&proxy));

        // Clearnet-only node: no proxy -> reject .onion instead of leaking DNS
        let no_proxy = Config::default();
        assert!(proxy_for_url(&no_proxy, &clearnet).unwrap().is_none());
        assert!(proxy_for_url(&no_proxy, &onion).is_err());
    }

    #[test]
    fn test_parse_lnurl_json_responses() {
        let cb: LnurlpCallback = parse_lnurl_json(br#"{"pr":"lnbc1test"}"#, "callback").unwrap();
        assert_eq!(cb.pr, "lnbc1test");

        let cb_with_obj_routes: LnurlpCallback = parse_lnurl_json(
            br#"{"pr":"lnbc1test","routes":[{"foo":"bar"}]}"#,
            "callback",
        )
        .unwrap();
        assert_eq!(cb_with_obj_routes.pr, "lnbc1test");

        let err = parse_lnurl_json::<LnurlpCallback>(
            br#"{"status":"ERROR","reason":"amount out of bounds"}"#,
            "callback",
        )
        .unwrap_err();
        assert!(err.to_string().contains("amount out of bounds"));
    }

    #[test]
    fn test_is_lud01_url() {
        assert!(is_lud01_url(
            &bitreq::Url::parse("https://service.com/api?q=1").unwrap()
        ));
        assert!(is_lud01_url(
            &bitreq::Url::parse("https://sub.example.org/x").unwrap()
        ));
        assert!(is_lud01_url(
            &bitreq::Url::parse("http://abcdefghijklmnop.onion/x").unwrap()
        ));
        assert!(is_lud01_url(
            &bitreq::Url::parse("http://abcdefghijklmnop.onion:8080/x").unwrap()
        ));
        assert!(is_lud01_url(
            &bitreq::Url::parse("http://localhost:9737/x").unwrap()
        ));
        assert!(is_lud01_url(
            &bitreq::Url::parse("http://localhost./x").unwrap()
        ));
        assert!(is_lud01_url(
            &bitreq::Url::parse("http://127.0.0.1:8081/x").unwrap()
        ));
        assert!(is_lud01_url(
            &bitreq::Url::parse("http://[::1]:8080/x").unwrap()
        ));
        assert!(!is_lud01_url(
            &bitreq::Url::parse("http://service.com/x").unwrap()
        ));
        assert!(!is_lud01_url(
            &bitreq::Url::parse("http://service.com.onion.evil.com/x").unwrap()
        ));
        assert!(!is_lud01_url(
            &bitreq::Url::parse("http://notonion.com/x").unwrap()
        ));
        assert!(!is_lud01_url(
            &bitreq::Url::parse("http://mylocalhost.com/x").unwrap()
        ));
        assert!(!is_lud01_url(
            &bitreq::Url::parse("http://127.0.0.1.evil.com/x").unwrap()
        ));
        assert!(!is_lud01_url(
            &bitreq::Url::parse("http://.onion/x").unwrap()
        ));
        assert!(!is_lud01_url(
            &bitreq::Url::parse("ftp://service.com/x").unwrap()
        ));
    }
}
