use anyhow::{Error, anyhow};
use cln_plugin::Plugin;
use cln_rpc::{
    hooks::{
        actions::{
            RpcCommandAction,
            RpcCommandReplace,
            RpcCommandReplaceJsonrpc,
            RpcCommandResult,
            RpcCommandReturn,
            RpcCommandReturnError,
        },
        events::RpcCommandEvent,
    },
    primitives::JsonObjectOrArray,
};
use serde_json::Map;

use crate::{
    budget::budget_check,
    fetch::{resolve_invstring, resolve_offer_invoice},
    parse::convert_pay_to_xpay,
    structs::{Config, Paycmd, PluginState, strip_uri_scheme},
};

fn continue_action() -> RpcCommandAction {
    RpcCommandAction {
        return_: None,
        replace: None,
        result: Some(RpcCommandResult::CONTINUE),
    }
}

fn error_action(message: String) -> RpcCommandAction {
    RpcCommandAction {
        return_: Some(RpcCommandReturn {
            error: Some(RpcCommandReturnError {
                code: -32602,
                message,
            }),
            result: None,
        }),
        replace: None,
        result: None,
    }
}

pub async fn hook_handler(
    plugin: Plugin<PluginState>,
    args: RpcCommandEvent,
) -> Result<RpcCommandAction, Error> {
    let mut paycmd = match args.rpc_command.method.as_str() {
        "xpay" => Paycmd::Xpay,
        "pay" => Paycmd::Pay,
        "renepay" => Paycmd::Renepay,
        "setconfig" => {
            if let Err(e) = check_setconfig(args.rpc_command.params) {
                return Ok(error_action(e.to_string()));
            }
            return Ok(continue_action());
        }
        _ => return Ok(continue_action()),
    };

    log::debug!("params: {:?}", args.rpc_command.params);

    let config = plugin.state().config.lock().clone();

    let args_ready = match paycmd {
        Paycmd::Pay => !config.payargs.is_empty(),
        Paycmd::Xpay => !config.xpayargs.is_empty(),
        Paycmd::Renepay => !config.renepayargs.is_empty(),
    };
    if !args_ready {
        log::debug!("{paycmd:?} not available, passing through");
        return Ok(continue_action());
    }

    let mut params_as_object = match params_to_object(args.rpc_command.params, paycmd, &config) {
        Ok(o) => o,
        Err(e) => return Ok(error_action(e.to_string())),
    };
    log::debug!("params_obj: {params_as_object:?}");

    match resolve_invstring(plugin.clone(), &mut params_as_object).await {
        Ok(_) => {}
        Err(e) => {
            params_as_object.remove("message");
            return Ok(error_action(format!("payany could not fetch invoice: {e}")));
        }
    }

    if let Err(e) = resolve_offer_invoice(plugin.clone(), &config, &mut params_as_object).await {
        return Ok(error_action(format!("payany could not fetch invoice: {e}")));
    }

    if let Err(e) = handle_offer_message(paycmd, &config, &mut params_as_object) {
        return Ok(error_action(format!("payany: {e}")));
    }
    params_as_object.remove("message");

    let reserved_payment_hash = match budget_check(plugin.clone(), &params_as_object, paycmd).await
    {
        Ok(hash) => hash,
        Err(e) => return Ok(error_action(format!("payany budget exceeded: {e}"))),
    };

    if config.xpay_handle_pay && paycmd == Paycmd::Pay {
        if let Err(e) = convert_pay_to_xpay(plugin.clone(), &mut params_as_object).await {
            if let Some(hash) = reserved_payment_hash {
                plugin.state().budget_reserved.lock().remove(&hash);
            }
            return Ok(error_action(format!(
                "payany conversion to xpay failed: {e}"
            )));
        }
        paycmd = Paycmd::Xpay;
    }

    let result = RpcCommandAction {
        return_: None,
        replace: Some(RpcCommandReplace {
            jsonrpc: RpcCommandReplaceJsonrpc::NUM_2_0,
            id: args.rpc_command.id,
            method: match paycmd {
                Paycmd::Pay => "pay",
                Paycmd::Xpay => "xpay",
                Paycmd::Renepay => "renepay",
            }
            .to_owned(),
            params: JsonObjectOrArray::Object(params_as_object),
        }),
        result: None,
    };
    log::debug!("{result:?}");
    Ok(result)
}

fn params_to_object(
    raw_params: JsonObjectOrArray,
    paycmd: Paycmd,
    config: &Config,
) -> Result<Map<String, serde_json::Value>, Error> {
    let params = match raw_params {
        JsonObjectOrArray::Array(p_arr) => {
            let mut params = Map::with_capacity(p_arr.len());
            let expected_args = match paycmd {
                Paycmd::Pay => {
                    if p_arr.len() > config.payargs.len() {
                        return Err(anyhow!("payany: too many arguments for pay"));
                    }
                    &config.payargs
                }
                Paycmd::Xpay => {
                    if p_arr.len() > config.xpayargs.len() {
                        return Err(anyhow!("payany: too many arguments for xpay"));
                    }
                    &config.xpayargs
                }
                Paycmd::Renepay => {
                    if p_arr.len() > config.renepayargs.len() {
                        return Err(anyhow!("payany: too many arguments for renepay"));
                    }
                    &config.renepayargs
                }
            };
            for (i, val) in p_arr.into_iter().enumerate() {
                params.insert(expected_args[i].clone(), val);
            }
            params
        }
        JsonObjectOrArray::Object(map) => map,
    };

    for param in params.keys() {
        match paycmd {
            Paycmd::Pay => {
                if !config.payargs.contains(param) && param != "bolt11" {
                    return Err(anyhow!("unknown `pay` param: {param}"));
                }
            }
            Paycmd::Xpay => {
                if !config.xpayargs.contains(param) {
                    return Err(anyhow!("unknown `xpay` param: {param}"));
                }
            }
            Paycmd::Renepay => {
                if !config.renepayargs.contains(param) {
                    return Err(anyhow!("unknown `renepay` param: {param}"));
                }
            }
        }
    }

    match paycmd {
        Paycmd::Pay => {
            if params.contains_key("invstring") && params.contains_key("bolt11") {
                return Err(anyhow!(
                    "cannot specify both `invstring` and `bolt11` for `pay`"
                ));
            }
            if !params.contains_key("invstring") && !params.contains_key("bolt11") {
                return Err(anyhow!(
                    "missing required parameter for `pay`: `invstring`/`bolt11`"
                ));
            }
        }
        Paycmd::Xpay => {
            if !params.contains_key(&config.xpayargs[0]) {
                return Err(anyhow!(
                    "missing required parameter for `xpay`: {}",
                    config.xpayargs[0]
                ));
            }
        }
        Paycmd::Renepay => {
            if !params.contains_key(&config.renepayargs[0]) {
                return Err(anyhow!(
                    "missing required parameter for `renepay`: {}",
                    config.renepayargs[0]
                ));
            }
        }
    }
    Ok(params)
}

fn handle_offer_message(
    paycmd: Paycmd,
    config: &Config,
    params: &mut Map<String, serde_json::Value>,
) -> Result<(), anyhow::Error> {
    let invstring = params
        .get("invstring")
        .or_else(|| params.get("bolt11"))
        .and_then(|v| v.as_str());
    let Some(invstring) = invstring else {
        return Ok(());
    };
    let invstring = strip_uri_scheme(invstring);
    let is_offer = invstring.to_lowercase().starts_with("lno") || invstring.contains('@');
    if !is_offer {
        return Ok(());
    }
    if !params.contains_key("message") {
        return Ok(());
    }
    if params.contains_key("payer_note") {
        return Err(anyhow!("cannot set both message and payer_note"));
    }
    let args = match paycmd {
        Paycmd::Pay if config.xpay_handle_pay => &config.xpayargs,
        Paycmd::Pay => &config.payargs,
        Paycmd::Xpay => &config.xpayargs,
        Paycmd::Renepay => &config.renepayargs,
    };
    if !args.iter().any(|a| a.eq("payer_note")) {
        return Err(anyhow!(
            "message for offers requires the `payer_note` argument, upgrade CLN to v26.04 and \
            use `xpay` to support it"
        ));
    }
    let message = match params.remove("message").unwrap() {
        serde_json::Value::Number(number) => serde_json::Value::String(number.to_string()),
        other => other,
    };
    params.insert("payer_note".to_owned(), message);
    Ok(())
}

fn check_setconfig(param_val: JsonObjectOrArray) -> Result<(), anyhow::Error> {
    let config;
    let val;
    match param_val {
        JsonObjectOrArray::Array(values) => {
            if let Some(f) = values.first() {
                config = f.as_str().map(std::borrow::ToOwned::to_owned);
            } else {
                return Ok(());
            }
            val = values.get(1).cloned();
        }
        JsonObjectOrArray::Object(map) => {
            config = map
                .get("config")
                .and_then(|s| s.as_str().map(std::borrow::ToOwned::to_owned));
            val = map.get("val").cloned();
        }
    }
    let Some(config) = config else {
        return Ok(());
    };
    if config.eq_ignore_ascii_case("xpay-handle-pay") {
        let val = val.filter(|v| !v.is_null()).ok_or_else(|| {
            anyhow!("Setting xpay-handle-pay to true when payany is active is blocked")
        })?;

        if let Some(v_b) = val.as_bool() {
            if v_b {
                return Err(anyhow!(
                    "Setting xpay-handle-pay to true when payany is active is blocked"
                ));
            }
            return Ok(());
        } else if let Some(s) = val.as_str() {
            if s.eq_ignore_ascii_case("true") || s.eq_ignore_ascii_case("1") {
                return Err(anyhow!(
                    "Setting xpay-handle-pay to true when payany is active is blocked"
                ));
            }
            return Ok(());
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use cln_rpc::primitives::JsonObjectOrArray;
    use serde_json::{Map, json};

    use super::{check_setconfig, continue_action, error_action, params_to_object};
    use crate::structs::{Config, Paycmd};

    fn test_config() -> Config {
        Config {
            payargs: vec![
                "invstring".to_owned(),
                "amount_msat".to_owned(),
                "message".to_owned(),
            ],
            xpayargs: vec![
                "invstring".to_owned(),
                "amount_msat".to_owned(),
                "message".to_owned(),
            ],
            renepayargs: vec![
                "invstring".to_owned(),
                "amount_msat".to_owned(),
                "message".to_owned(),
            ],
            ..Config::default()
        }
    }

    #[test]
    fn test_hook_action_serialization() {
        assert_eq!(
            serde_json::to_value(continue_action()).unwrap(),
            json!({"result": "continue"})
        );
        assert_eq!(
            serde_json::to_value(error_action("bad params".to_owned())).unwrap(),
            json!({"return": {"error": {"code": -32602, "message": "bad params"}}})
        );
    }

    #[test]
    fn test_params_to_object() {
        let cfg = test_config();

        let obj = params_to_object(
            JsonObjectOrArray::Array(vec![json!("lnbc1test"), json!(1000)]),
            Paycmd::Xpay,
            &cfg,
        )
        .unwrap();
        assert_eq!(obj.get("invstring"), Some(&json!("lnbc1test")));
        assert_eq!(obj.get("amount_msat"), Some(&json!(1000)));

        let mut map = Map::new();
        map.insert("bolt11".to_owned(), json!("lnbc1test"));
        let obj = params_to_object(JsonObjectOrArray::Object(map), Paycmd::Pay, &cfg).unwrap();
        assert_eq!(obj.get("bolt11"), Some(&json!("lnbc1test")));

        assert!(params_to_object(JsonObjectOrArray::Array(vec![]), Paycmd::Xpay, &cfg).is_err());
        assert!(
            params_to_object(
                JsonObjectOrArray::Array(vec![json!("a"), json!(1), json!("m"), json!("extra")]),
                Paycmd::Xpay,
                &cfg
            )
            .is_err()
        );
    }

    #[test]
    fn test_check_setconfig() {
        assert!(
            check_setconfig(JsonObjectOrArray::Array(vec![
                json!("xpay-handle-pay"),
                json!(true)
            ]))
            .is_err()
        );
        assert!(check_setconfig(JsonObjectOrArray::Array(vec![json!("xpay-handle-pay")])).is_err());
        assert!(
            check_setconfig(JsonObjectOrArray::Array(vec![
                json!("xpay-handle-pay"),
                json!(false)
            ]))
            .is_ok()
        );
    }
}
