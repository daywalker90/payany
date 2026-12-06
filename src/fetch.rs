use std::path::Path;

use anyhow::{Error, anyhow};
use cln_plugin::Plugin;
use cln_rpc::{
    ClnRpc,
    model::{
        requests::{DecodeRequest, Fetchbip353Request, FetchinvoiceRequest},
        responses::DecodeType,
    },
    primitives::Amount,
};
use serde_json::{Map, json};

use crate::{
    lnurl::{process_lnurl_invoice, resolve_lnurl, try_fetch_lnurl},
    structs::{Config, PluginState, strip_uri_scheme},
};

#[derive(Debug)]
pub enum ResolveOutcome {
    /// The invstring was resolved and is ready to be used, or needs no further
    /// action from the caller.
    Resolved,
    /// Resolution was skipped, but the caller may still fall back to another
    /// mechanism (e.g. BIP353) with the original invstring. Carries the reason.
    Fallback(Error),
}

pub async fn resolve_invstring(
    plugin: Plugin<PluginState>,
    params: &mut Map<String, serde_json::Value>,
) -> Result<ResolveOutcome, Error> {
    let invstring_name = if params.get("invstring").is_some() {
        "invstring"
    } else if params.get("bolt11").is_some() {
        "bolt11"
    } else {
        return Err(anyhow!("missing required parameter: `invstring`/`bolt11`"));
    };
    let invstring_raw = if let Some(invstr) = params.get(invstring_name) {
        invstr
            .as_str()
            .ok_or_else(|| anyhow!("{invstring_name} must be a string: {invstr}"))?
            .to_owned()
    } else {
        return Err(anyhow!("missing required parameter: {invstring_name}"));
    };
    let invstring_stripped = strip_uri_scheme(&invstring_raw);
    if invstring_stripped.len() != invstring_raw.len() {
        params.insert(invstring_name.to_owned(), json!(invstring_stripped));
    }
    let invstring_lower = invstring_stripped.to_lowercase();
    let invstring_lower = invstring_lower.as_str();
    let amount_msat = if let Some(amt) = params.get("amount_msat") {
        Some(Amount::from_msat(amt.as_u64().ok_or_else(|| {
            anyhow!("`amount_msat` must be an integer")
        })?))
    } else {
        None
    };
    let message = if let Some(msg) = params.get("message") {
        match msg {
            serde_json::Value::Number(number) => Some(number.to_string()),
            serde_json::Value::String(s) => Some(s.to_owned()),
            _ => return Err(anyhow!("`message` must be a string")),
        }
    } else {
        None
    };

    if invstring_lower.starts_with("lnurl") {
        log::debug!("lnurl detected");
        if amount_msat.is_none() {
            return Err(anyhow!("lnurl: missing amount_msat"));
        }
        return resolve_lnurl(
            plugin,
            invstring_name,
            invstring_lower,
            None,
            amount_msat.unwrap(),
            message,
            params,
        )
        .await
        .map(|()| ResolveOutcome::Resolved);
    } else if invstring_lower.contains('@') {
        log::debug!("lnaddress detected");
        if amount_msat.is_none() {
            return Err(anyhow!("lnaddress: missing amount_msat"));
        }
        return resolve_lnaddress(
            plugin,
            invstring_name,
            invstring_lower,
            amount_msat.unwrap(),
            message,
            params,
        )
        .await;
    } else if invstring_lower.starts_with("lno") {
        log::debug!("regular bolt12 offer forwarded");
        return Ok(ResolveOutcome::Resolved);
    }
    log::debug!("regular invoice forwarded");
    Ok(ResolveOutcome::Resolved)
}

pub async fn resolve_offer_invoice(
    plugin: Plugin<PluginState>,
    config: &Config,
    params: &mut Map<String, serde_json::Value>,
) -> Result<(), Error> {
    let invstring_name = if params.contains_key("invstring") {
        "invstring"
    } else if params.contains_key("bolt11") {
        "bolt11"
    } else {
        return Ok(());
    };
    let Some(invstring) = params.get(invstring_name).and_then(|v| v.as_str()) else {
        return Ok(());
    };
    let invstring = strip_uri_scheme(invstring);
    if !invstring.to_lowercase().starts_with("lno") && !invstring.contains('@') {
        return Ok(());
    }
    if config.budget_amount_msat.is_none() || config.budget_per.is_none() {
        return Ok(());
    }

    if params.contains_key("payer_note") && params.contains_key("message") {
        return Err(anyhow!("cannot set both message and payer_note"));
    }
    let amount_msat = params
        .get("amount_msat")
        .and_then(serde_json::Value::as_u64);
    let payer_note = match params.get("payer_note").or_else(|| params.get("message")) {
        Some(serde_json::Value::String(s)) => Some(s.to_owned()),
        Some(serde_json::Value::Number(n)) => Some(n.to_string()),
        Some(_) => return Err(anyhow!("`payer_note`/`message` must be a string")),
        None => None,
    };

    let mut rpc = ClnRpc::new(
        Path::new(&plugin.configuration().lightning_dir).join(plugin.configuration().rpc_file),
    )
    .await?;

    let (offer_string, bip353_addr) = if invstring.to_lowercase().starts_with("lno") {
        (invstring.to_owned(), None)
    } else {
        let bip353 = rpc
            .call_typed(&Fetchbip353Request {
                address: invstring.to_owned(),
            })
            .await?;
        let offer = bip353
            .instructions
            .iter()
            .find_map(|i| i.offer.clone())
            .ok_or_else(|| anyhow!("bip353 response did not contain an offer"))?;
        (offer, Some(invstring.to_owned()))
    };

    let offer_decoded = rpc
        .call_typed(&DecodeRequest {
            string: offer_string.clone(),
        })
        .await?;
    if !offer_decoded.valid || offer_decoded.item_type != DecodeType::BOLT12_OFFER {
        return Err(anyhow!("Not a valid bolt12 offer: {offer_string}"));
    }
    if let Some(currency) = offer_decoded.offer_currency {
        return Err(anyhow!(
            "Cannot pay offer in different currency: {currency}"
        ));
    }
    if offer_decoded.offer_recurrence.is_some() {
        return Err(anyhow!("Cannot pay recurring offers"));
    }
    let offer_amount_msat = offer_decoded.offer_amount_msat.map(|a| a.msat());
    let fetch_amount_msat = match offer_amount_msat {
        Some(offer_amt) => {
            if let Some(amt) = amount_msat {
                if amt < offer_amt {
                    return Err(anyhow!(
                        "Offer amount is {offer_amt}msat, amount_msat must be at least that,\
                         not {amt}"
                    ));
                }
                Some(amt)
            } else {
                None
            }
        }
        None => Some(amount_msat.ok_or_else(|| anyhow!("Must specify amount for this offer"))?),
    };

    let fetched = rpc
        .call_typed(&FetchinvoiceRequest {
            amount_msat: fetch_amount_msat.map(Amount::from_msat),
            bip353: bip353_addr,
            payer_metadata: None,
            payer_note,
            quantity: None,
            recurrence_counter: None,
            recurrence_label: None,
            recurrence_start: None,
            timeout: None,
            offer: offer_string,
        })
        .await?;

    let invoice_decoded = rpc
        .call_typed(&DecodeRequest {
            string: fetched.invoice.clone(),
        })
        .await?;
    if !invoice_decoded.valid || invoice_decoded.item_type != DecodeType::BOLT12_INVOICE {
        return Err(anyhow!(
            "fetchinvoice did not return a valid bolt12 invoice"
        ));
    }
    let invoice_amt = invoice_decoded
        .invoice_amount_msat
        .ok_or_else(|| anyhow!("Fetched invoice has no amount"))?
        .msat();
    let expected_msat = fetch_amount_msat
        .or(offer_amount_msat)
        .ok_or_else(|| anyhow!("Could not determine expected invoice amount"))?;
    if invoice_amt != expected_msat {
        return Err(anyhow!(
            "Invoice amount is {invoice_amt}, but expected {expected_msat}"
        ));
    }

    params.insert(invstring_name.to_owned(), json!(fetched.invoice));
    params.remove("amount_msat");
    params.remove("payer_note");
    params.remove("message");
    log::debug!("fetched bolt12 invoice for offer");
    Ok(())
}

fn lnurlp_base_url(domain: &str, user: &str) -> Result<String, Error> {
    if user.is_empty()
        || user == "."
        || user == ".."
        || user
            .chars()
            .any(|c| matches!(c, '/' | '\\' | '?' | '#') || c.is_whitespace() || c.is_control())
    {
        return Err(anyhow!("LN-address has invalid username: {user}"));
    }
    if domain.is_empty()
        || domain
            .chars()
            .any(|c| matches!(c, '/' | '\\' | '?' | '#') || c.is_whitespace() || c.is_control())
    {
        return Err(anyhow!("LN-address has invalid domain: {domain}"));
    }

    let host = if let Some(rest) = domain.strip_prefix('[') {
        match rest.find(']') {
            Some(end) => &domain[..end + 2],
            None => return Err(anyhow!("LN-address has invalid IPv6 domain: {domain}")),
        }
    } else {
        domain.split(':').next().unwrap_or(domain)
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();

    let scheme = if host == "localhost"
        || host == "127.0.0.1"
        || host == "[::1]"
        || (host.len() > ".onion".len() && host.ends_with(".onion"))
    {
        "http"
    } else {
        "https"
    };

    let url = format!("{scheme}://{domain}/.well-known/lnurlp/{user}");
    bitreq::Url::parse(&url).map_err(|e| anyhow!("LN-address produces invalid URL: {e}"))?;
    Ok(url)
}

async fn resolve_lnaddress(
    plugin: Plugin<PluginState>,
    invstring_name: &str,
    lnaddress: &str,
    amount_msat: Amount,
    message: Option<String>,
    params: &mut Map<String, serde_json::Value>,
) -> Result<ResolveOutcome, Error> {
    let address_parts = lnaddress.split('@').collect::<Vec<&str>>();

    if address_parts.len() != 2 {
        return Err(anyhow!("LN-address invalid: {lnaddress}"));
    }

    let user = address_parts.first().unwrap();

    let domain = address_parts.get(1).unwrap();

    let ln_service_url = lnurlp_base_url(domain, user)?;

    let config = plugin.state().config.lock().clone();

    let lnurlp_callback = match try_fetch_lnurl(
        &config,
        Some(lnaddress),
        ln_service_url,
        amount_msat,
        message,
    )
    .await
    {
        Ok(cb) => cb,
        Err(e) => {
            log::info!("Error fetching lnurlp config: {e}, trying bip353 instead...");
            return Ok(ResolveOutcome::Fallback(e));
        }
    };

    match process_lnurl_invoice(plugin, invstring_name, lnurlp_callback, amount_msat, params).await
    {
        Ok(()) => Ok(ResolveOutcome::Resolved),
        Err(lnurl_error) => Err(anyhow!("Error fetching invoice from lnurl: {lnurl_error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::lnurlp_base_url;

    #[test]
    fn test_local_hosts_use_http() {
        assert_eq!(
            lnurlp_base_url("localhost", "user").unwrap(),
            "http://localhost/.well-known/lnurlp/user"
        );
        assert_eq!(
            lnurlp_base_url("localhost:9737", "user").unwrap(),
            "http://localhost:9737/.well-known/lnurlp/user"
        );
        assert_eq!(
            lnurlp_base_url("127.0.0.1", "user").unwrap(),
            "http://127.0.0.1/.well-known/lnurlp/user"
        );
        assert_eq!(
            lnurlp_base_url("127.0.0.1:8081", "user").unwrap(),
            "http://127.0.0.1:8081/.well-known/lnurlp/user"
        );
        assert_eq!(
            lnurlp_base_url("[::1]:8080", "user").unwrap(),
            "http://[::1]:8080/.well-known/lnurlp/user"
        );
        assert_eq!(
            lnurlp_base_url("LOCALHOST.", "user").unwrap(),
            "http://LOCALHOST./.well-known/lnurlp/user"
        );
    }

    #[test]
    fn test_lookalike_hosts_use_https() {
        assert_eq!(
            lnurlp_base_url("mylocalhost.com", "user").unwrap(),
            "https://mylocalhost.com/.well-known/lnurlp/user"
        );
        assert_eq!(
            lnurlp_base_url("localhost.com", "user").unwrap(),
            "https://localhost.com/.well-known/lnurlp/user"
        );
        assert_eq!(
            lnurlp_base_url("127.0.0.1.evil.com", "user").unwrap(),
            "https://127.0.0.1.evil.com/.well-known/lnurlp/user"
        );
        assert_eq!(
            lnurlp_base_url("2127.0.0.1", "user").unwrap(),
            "https://2127.0.0.1/.well-known/lnurlp/user"
        );
    }

    #[test]
    fn test_onion_hosts_use_http() {
        assert_eq!(
            lnurlp_base_url("abcdefghijklmnop.onion", "user").unwrap(),
            "http://abcdefghijklmnop.onion/.well-known/lnurlp/user"
        );
        assert_eq!(
            lnurlp_base_url("abcdefghijklmnop.onion:8080", "user").unwrap(),
            "http://abcdefghijklmnop.onion:8080/.well-known/lnurlp/user"
        );
        assert_eq!(
            lnurlp_base_url("notonion.com", "user").unwrap(),
            "https://notonion.com/.well-known/lnurlp/user"
        );
    }

    #[test]
    fn test_invalid_lnaddress_parts_rejected() {
        assert!(lnurlp_base_url("evil.com/x.onion", "user").is_err());
        assert!(lnurlp_base_url("localhost:80/evil", "user").is_err());
        assert!(lnurlp_base_url("", "user").is_err());
        assert!(lnurlp_base_url("example.com", "").is_err());
        assert!(lnurlp_base_url("example.com", "..").is_err());
        assert!(lnurlp_base_url("example.com", "../admin").is_err());
        assert!(lnurlp_base_url("example.com", "user?foo=bar").is_err());
        assert!(lnurlp_base_url("example.com", "user#frag").is_err());
        assert!(lnurlp_base_url("[::1", "user").is_err());
    }
}
