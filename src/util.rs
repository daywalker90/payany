use std::path::Path;

use anyhow::anyhow;
use bitreq::Proxy;
use cln_plugin::ConfiguredPlugin;
use cln_rpc::{
    ClnRpc,
    model::requests::{ListconfigsRequest, SetconfigRequest},
};

use crate::PluginState;

pub async fn check_handle_option(
    plugin: &ConfiguredPlugin<PluginState, tokio::io::Stdin, tokio::io::Stdout>,
) -> Result<(), anyhow::Error> {
    let mut rpc = ClnRpc::new(
        Path::new(&plugin.configuration().lightning_dir).join(plugin.configuration().rpc_file),
    )
    .await?;
    let listconfigs: serde_json::Value = rpc
        .call_raw(
            "listconfigs",
            &ListconfigsRequest {
                config: Some("xpay-handle-pay".to_owned()),
            },
        )
        .await?;
    let raw_configs = listconfigs
        .get("configs")
        .ok_or_else(|| anyhow!("no configs object"))?;
    let should_disable = match raw_configs.get("xpay-handle-pay") {
        Some(xpay_handle_pay) => xpay_handle_pay
            .get("value_bool")
            .ok_or_else(|| anyhow!("no value_bool in xpay_handle_pay"))?
            .as_bool()
            .ok_or_else(|| anyhow!("value_bool in xpay_handle_pay is not a bool"))?,
        // Since CLN v26.12 `xpay-handle-pay` is deprecated and omitted from
        // `listconfigs` when unset while still defaulting to `true`.
        // Reaching here means `listconfigs` accepted the config name (so
        // `allow-deprecated-apis` is enabled and `xpay-handle-pay` is active).
        None => true,
    };
    if should_disable {
        tokio::spawn(async move {
            if let Err(e) = rpc
                .call_typed(&SetconfigRequest {
                    transient: Some(true),
                    val: Some("false".to_owned()),
                    config: "xpay-handle-pay".to_owned(),
                })
                .await
            {
                log::warn!("{e}");
            }
        });
        log::info!("Found activated `xpay-handle-pay`, `payany` deactivated it!");
    }
    Ok(())
}

pub fn get_proxy(
    plugin: &ConfiguredPlugin<PluginState, tokio::io::Stdin, tokio::io::Stdout>,
) -> Result<(Option<Proxy>, bool), anyhow::Error> {
    let always_use_proxy = plugin.configuration().always_use_proxy.unwrap_or(false);
    let Some(proxy_info) = plugin.configuration().proxy else {
        return Ok((None, always_use_proxy));
    };
    let proxy = Proxy::new_socks5(format!(
        "socks5h://{}:{}",
        proxy_info.address, proxy_info.port
    ))?;
    Ok((Some(proxy), always_use_proxy))
}
