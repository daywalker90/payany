use std::{collections::HashMap, str::FromStr, sync::Arc, time::Instant};

use bitreq::Proxy;
use cln_rpc::primitives::Amount;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

pub const URI_SCHEMES: [&str; 3] = ["lightning:", "lno:", "lnurl:"];

pub fn strip_uri_scheme(s: &str) -> &str {
    for scheme in URI_SCHEMES {
        if let Some(prefix) = s.get(..scheme.len()) {
            if prefix.eq_ignore_ascii_case(scheme) {
                return &s[scheme.len()..];
            }
        }
    }
    s
}

#[derive(Debug, Clone)]
pub struct PluginState {
    pub config: Arc<Mutex<Config>>,
    pub pay_index: Arc<Mutex<u64>>,
    pub budget_lock: Arc<tokio::sync::Mutex<()>>,
    pub budget_reserved: Arc<Mutex<HashMap<String, (u64, Instant)>>>,
}
impl Default for PluginState {
    fn default() -> PluginState {
        PluginState {
            config: Arc::new(Mutex::new(Config::default())),
            pay_index: Arc::new(Mutex::new(0)),
            budget_lock: Arc::new(tokio::sync::Mutex::new(())),
            budget_reserved: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Config {
    pub budget_per: Option<u64>,
    pub budget_amount_msat: Option<Amount>,
    pub xpay_handle_pay: bool,
    pub payargs: Vec<String>,
    pub xpayargs: Vec<String>,
    pub renepayargs: Vec<String>,
    pub strict_lnurl: bool,
    pub tor_proxy: Option<Proxy>,
    pub always_use_proxy: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Paycmd {
    Pay,
    Xpay,
    Renepay,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct LnurlpConfig {
    pub callback: String,
    #[serde(rename = "maxSendable")]
    pub max_sendable: u64,
    #[serde(rename = "minSendable")]
    pub min_sendable: u64,
    pub metadata: String,
    pub tag: String,
    #[serde(rename = "commentAllowed")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment_allowed: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct LnurlpCallback {
    pub pr: String,
}

#[derive(Debug)]
pub enum TimeUnit {
    Second,
    Minute,
    Hour,
    Day,
    Week,
}

impl FromStr for TimeUnit {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "second" | "seconds" | "sec" | "secs" | "s" => Ok(TimeUnit::Second),
            "minute" | "minutes" | "min" | "mins" | "m" => Ok(TimeUnit::Minute),
            "hour" | "hours" | "h" => Ok(TimeUnit::Hour),
            "day" | "days" | "d" => Ok(TimeUnit::Day),
            "week" | "weeks" | "w" => Ok(TimeUnit::Week),
            _ => Err(format!("Unsupported time unit: {s}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::strip_uri_scheme;

    #[test]
    fn test_strip_uri_scheme() {
        assert_eq!(strip_uri_scheme("lightning:lno1abc"), "lno1abc");
        assert_eq!(strip_uri_scheme("LIGHTNING:LNO1ABC"), "LNO1ABC");
        assert_eq!(strip_uri_scheme("lno:lno1abc"), "lno1abc");
        assert_eq!(strip_uri_scheme("lnurl:LNURL1ABC"), "LNURL1ABC");
        assert_eq!(
            strip_uri_scheme("lightning:user@Example.COM"),
            "user@Example.COM"
        );
        assert_eq!(strip_uri_scheme("lno1abc"), "lno1abc");
        assert_eq!(strip_uri_scheme("äöü"), "äöü");
    }
}
