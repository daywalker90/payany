use std::{
    collections::{HashMap, HashSet},
    path::Path,
    time::{Duration, Instant},
};

use anyhow::anyhow;
use cln_plugin::Plugin;
use cln_rpc::{
    ClnRpc,
    model::{
        requests::{
            DecodeRequest,
            GetinfoRequest,
            ListsendpaysIndex,
            ListsendpaysRequest,
            ListsendpaysStatus,
        },
        responses::DecodeType,
    },
};
use jiff::Timestamp;
use serde_json::Map;

use crate::{
    parse::get_maxfee,
    structs::{Paycmd, PluginState},
};

const RESERVATION_EXPIRY: Duration = Duration::from_secs(10);

fn checked_add_msat(a: u64, b: u64) -> Result<u64, anyhow::Error> {
    a.checked_add(b)
        .ok_or_else(|| anyhow!("Budget amount calculation overflowed: {a} + {b}"))
}

pub async fn budget_check(
    plugin: Plugin<PluginState>,
    params: &Map<String, serde_json::Value>,
    paycmd: Paycmd,
) -> Result<Option<String>, anyhow::Error> {
    let invstring_name = if params.get("invstring").is_some() {
        "invstring"
    } else if params.get("bolt11").is_some() {
        "bolt11"
    } else {
        return Err(anyhow!("missing required parameter: `invstring`/`bolt11`"));
    };
    let config = plugin.state().config.lock().clone();
    if config.budget_amount_msat.is_none() || config.budget_per.is_none() {
        return Ok(None);
    }
    let _budget_lock = plugin.state().budget_lock.lock().await;
    let now = Instant::now();
    let budget_amount_msat = config.budget_amount_msat.unwrap().msat();
    let budget_per = config.budget_per.unwrap();
    let now_stamp = u64::try_from(Timestamp::now().as_second())
        .map_err(|_| anyhow!("System clock is before Unix epoch"))?;
    let time_window = now_stamp.saturating_sub(budget_per);
    let pending_deadline = now_stamp.saturating_sub(2_592_000);
    let mut budget_amount_msat_used: u64 = 0;
    let mut pay_created_index = None;

    let mut rpc = ClnRpc::new(
        Path::new(&plugin.configuration().lightning_dir).join(plugin.configuration().rpc_file),
    )
    .await?;

    let invoice = match paycmd {
        Paycmd::Pay => params
            .get(invstring_name)
            .ok_or_else(|| {
                anyhow!(
                    "first parameter `{}` for `pay` not found",
                    config.payargs.first().unwrap()
                )
            })?
            .as_str()
            .unwrap()
            .to_owned(),
        Paycmd::Xpay => params
            .get(config.xpayargs.first().unwrap())
            .ok_or_else(|| {
                anyhow!(
                    "first parameter `{}` for `xpay` not found",
                    config.xpayargs.first().unwrap()
                )
            })?
            .as_str()
            .unwrap()
            .to_owned(),
        Paycmd::Renepay => params
            .get(config.renepayargs.first().unwrap())
            .ok_or_else(|| {
                anyhow!(
                    "first parameter `{}` for `renepay` not found",
                    config.renepayargs.first().unwrap()
                )
            })?
            .as_str()
            .unwrap()
            .to_owned(),
    };
    let invoice_decoded = rpc.call_typed(&DecodeRequest { string: invoice }).await?;
    if !invoice_decoded.valid {
        return Err(anyhow!("Invalid invoice decoded!"));
    }
    let (invoice_amt_msat, payment_hash) = match invoice_decoded.item_type {
        DecodeType::BOLT12_INVOICE => (
            invoice_decoded.invoice_amount_msat.map(|a| a.msat()),
            invoice_decoded
                .invoice_payment_hash
                .ok_or_else(|| anyhow!("No payment_hash in decoded invoice!"))?,
        ),
        DecodeType::BOLT11_INVOICE => (
            invoice_decoded.amount_msat.map(|a| a.msat()),
            invoice_decoded
                .payment_hash
                .ok_or_else(|| anyhow!("No payment_hash in decoded invoice!"))?
                .to_string(),
        ),
        _ => return Err(anyhow!("Wrong invoice type decoded!")),
    };

    let invoice_amt_msat = if let Some(inv_amt) = invoice_amt_msat {
        inv_amt
    } else {
        params
            .get("amount_msat")
            .ok_or_else(|| anyhow!("amountless invoice with no amount_msat given"))?
            .as_u64()
            .ok_or_else(|| anyhow!("amount_msat is not an integer"))?
    };

    let mut reserved: HashMap<String, (u64, Instant)> = {
        let mut budget_reserved = plugin.state().budget_reserved.lock();
        budget_reserved.retain(|_, (_, approved_at)| approved_at.elapsed() < RESERVATION_EXPIRY);
        budget_reserved.clone()
    };
    reserved.remove(&payment_hash);

    let getinfo = rpc.call_typed(&GetinfoRequest {}).await?;

    let maxfee = get_maxfee(
        params.get("maxfee").cloned(),
        params.get("maxfeepercent").cloned(),
        params.get("exemptfee").cloned(),
        invoice_amt_msat,
    )?;

    let current_payment_msat = checked_add_msat(invoice_amt_msat, maxfee)?;
    budget_amount_msat_used = checked_add_msat(budget_amount_msat_used, current_payment_msat)?;

    if budget_amount_msat_used > budget_amount_msat {
        return Err(anyhow!(
            "Invoice amount+fee is greater than budget already!"
        ));
    }

    let old_index = *plugin.state().pay_index.lock();

    let pending_pays = rpc
        .call_typed(&ListsendpaysRequest {
            bolt11: None,
            index: Some(ListsendpaysIndex::CREATED),
            limit: None,
            payment_hash: None,
            start: Some(old_index),
            status: Some(ListsendpaysStatus::PENDING),
        })
        .await?
        .payments;
    let completed_pays = rpc
        .call_typed(&ListsendpaysRequest {
            bolt11: None,
            index: Some(ListsendpaysIndex::CREATED),
            limit: None,
            payment_hash: None,
            start: Some(old_index),
            status: Some(ListsendpaysStatus::COMPLETE),
        })
        .await?
        .payments;

    let mut seen_pending = HashSet::with_capacity(pending_pays.len());
    for pp in &pending_pays {
        seen_pending.insert(pp.created_index);
        reserved.remove(&pp.payment_hash.to_string());
        if let Some(dest) = pp.destination {
            if dest == getinfo.id {
                continue;
            }
        }
        if u64::from(pp.created_at) < pending_deadline {
            continue;
        }
        budget_amount_msat_used =
            checked_add_msat(budget_amount_msat_used, pp.amount_sent_msat.msat())?;

        if let Some(ci) = pay_created_index {
            if pp.created_index < ci {
                pay_created_index = Some(pp.created_index);
            }
        } else {
            pay_created_index = Some(pp.created_index);
        }
    }

    for cp in &completed_pays {
        reserved.remove(&cp.payment_hash.to_string());
        if seen_pending.contains(&cp.created_index) {
            continue;
        }
        if let Some(dest) = cp.destination {
            if dest == getinfo.id {
                continue;
            }
        }
        if u64::from(cp.completed_at.unwrap_or(cp.created_at)) < time_window {
            continue;
        }
        budget_amount_msat_used =
            checked_add_msat(budget_amount_msat_used, cp.amount_sent_msat.msat())?;

        if let Some(ci) = pay_created_index {
            if cp.created_index < ci {
                pay_created_index = Some(cp.created_index);
            }
        } else {
            pay_created_index = Some(cp.created_index);
        }
    }

    for (amount, _) in reserved.values() {
        budget_amount_msat_used = checked_add_msat(budget_amount_msat_used, *amount)?;
    }

    if let Some(index) = pay_created_index {
        *plugin.state().pay_index.lock() = index;
    }

    if budget_amount_msat_used > budget_amount_msat {
        return Err(anyhow!(
            "Budget would be exceeded! {budget_amount_msat_used}msat / {budget_amount_msat}msat"
        ));
    }

    plugin
        .state()
        .budget_reserved
        .lock()
        .insert(payment_hash.clone(), (current_payment_msat, Instant::now()));

    log::info!(
        "Within budget! {}msat / {}msat (check took {}ms)",
        budget_amount_msat_used,
        budget_amount_msat,
        now.elapsed().as_millis()
    );
    Ok(Some(payment_hash))
}

#[cfg(test)]
mod tests {
    use super::checked_add_msat;

    #[test]
    fn test_checked_add_msat() {
        assert_eq!(checked_add_msat(1_000, 2_500).unwrap(), 3_500);
        assert_eq!(checked_add_msat(u64::MAX, 0).unwrap(), u64::MAX);
        assert!(checked_add_msat(u64::MAX, 1).is_err());
        assert!(checked_add_msat(u64::MAX - 10, 11).is_err());
    }
}
