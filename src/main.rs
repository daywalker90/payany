use anyhow::anyhow;
use cln_plugin::{
    Builder,
    HookBuilder,
    HookFilter,
    RpcMethodBuilder,
    options::{DefaultBooleanConfigOption, IntegerConfigOption, StringConfigOption},
};
use hooks::hook_handler;
use parse::{get_startup_options, parse_pay_args, setconfig_callback};
use rpc::payany;
use structs::PluginState;
use util::check_handle_option;

use crate::util::get_proxy;

mod budget;
mod fetch;
mod hooks;
mod lnurl;
mod parse;
mod rpc;
mod structs;
mod util;

const OPT_PAYANY_BUDGET_PER: &str = "payany-budget-per";
const OPT_PAYANY_BUDGET_AMOUNT_MSAT: &str = "payany-budget-amount-msat";
const OPT_PAYANY_HANDLE_PAY: &str = "payany-xpay-handle-pay";
const OPT_PAYANY_STRICT_LNURL: &str = "payany-strict-lnurl";

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), anyhow::Error> {
    unsafe { std::env::set_var("CLN_PLUGIN_LOG", "payany=trace,info") };
    log_panics::init();

    let state = PluginState::default();

    let opt_payany_budget_per = StringConfigOption::new_str_no_default(
        OPT_PAYANY_BUDGET_PER,
        "Rolling time window for the payment budget",
    )
    .dynamic();
    let opt_payany_budget_amount_msat = IntegerConfigOption::new_i64_no_default(
        OPT_PAYANY_BUDGET_AMOUNT_MSAT,
        "Maximum amount in msat to spend in the budget window",
    )
    .dynamic();
    let opt_payany_handle_pay = DefaultBooleanConfigOption::new_bool_with_default(
        OPT_PAYANY_HANDLE_PAY,
        false,
        "Convert pay commands to xpay",
    )
    .dynamic();
    let opt_payany_strict_lnurl = DefaultBooleanConfigOption::new_bool_with_default(
        OPT_PAYANY_STRICT_LNURL,
        false,
        "Enforce strict LUD-06 and LUD-16 metadata checks",
    )
    .dynamic();

    let confplugin = match Builder::new(tokio::io::stdin(), tokio::io::stdout())
        .option(opt_payany_budget_per)
        .option(opt_payany_budget_amount_msat)
        .option(opt_payany_handle_pay)
        .option(opt_payany_strict_lnurl)
        .rpcmethod_from_builder(
            RpcMethodBuilder::new("payany", payany)
                .description("Fetch an invoice for an LNURL string or Lightning address")
                .usage("invstring amount_msat [message]"),
        )
        .hook_from_builder(
            HookBuilder::new_typed("rpc_command", hook_handler).filters(vec![
                HookFilter::Str("xpay".to_owned()),
                HookFilter::Str("pay".to_owned()),
                HookFilter::Str("renepay".to_owned()),
                HookFilter::Str("setconfig".to_owned()),
            ]),
        )
        .setconfig_callback(setconfig_callback)
        .dynamic()
        .configure()
        .await?
    {
        Some(plugin) => {
            match get_startup_options(&plugin, &state) {
                Ok(()) => &(),
                Err(e) => return plugin.disable(format!("{e}").as_str()).await,
            };
            log::debug!("read startup options done");

            plugin
        }
        None => return Err(anyhow!("Error configuring payany!")),
    };

    let (proxy, always_use_proxy) = match get_proxy(&confplugin) {
        Ok(p) => p,
        Err(e) => {
            return confplugin
                .disable(&format!("Error getting proxy: {e}"))
                .await;
        }
    };
    {
        let mut config = state.config.lock();
        config.tor_proxy = proxy;
        config.always_use_proxy = always_use_proxy;
    }

    match parse_pay_args(&confplugin, state.clone()).await {
        Ok(()) => (),
        Err(e) => {
            return confplugin
                .disable(&format!("Error parsing pay args: {e}"))
                .await;
        }
    }
    match check_handle_option(&confplugin).await {
        Ok(()) => (),
        Err(e) => log::info!("{e}"),
    }
    log::debug!("ready");

    match confplugin.start(state).await {
        Ok(plugin) => plugin.join().await,
        _ => Err(anyhow!("Error starting payany!")),
    }
}
