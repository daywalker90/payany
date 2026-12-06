<table border="0">
  <tr>
    <td>
      <a href="https://github.com/daywalker90/payany/actions/workflows/latest_v26.06.yml">
        <img src="https://github.com/daywalker90/payany/actions/workflows/latest_v26.06.yml/badge.svg?branch=master">
      </a>
    </td>
    <td>
      <a href="https://github.com/daywalker90/payany/actions/workflows/master_v26.06.yml">
        <img src="https://github.com/daywalker90/payany/actions/workflows/master_v26.06.yml/badge.svg?branch=master">
      </a>
    </td>
  </tr>
</table>


# payany
A [CLN](https://github.com/ElementsProject/lightning) plugin to supercharge CLN's **pay**/**xpay**/**renepay**. It can automatically fetch invoices for all the static lightning payment addresses out there. You can also set a budget for how much **pay**/**xpay**/**renepay** can spend in a specific time window.

If you want to receive via LNURL/ln-address with optional Zap support check out [clnaddress](https://github.com/daywalker90/clnaddress)

- **[Installation](#installation)**
- **[Building](#building)**
- **[Documentation](#documentation)**

# Installation
For general plugin installation instructions see the plugins repo [README.md](https://github.com/lightningd/plugins/blob/master/README.md#Installation)

Release binaries for
* x86_64-linux
* armv7-linux (Raspberry Pi 32bit)
* aarch64-linux (Raspberry Pi 64bit)
* universal-apple-darwin (macOS)

can be found on the [release](https://github.com/daywalker90/payany/releases) page. If you are unsure about your architecture you can run ``uname -m``.

# Building
You can build the plugin yourself instead of using the release binaries.
First clone the repo:

```
git clone https://github.com/daywalker90/payany.git
```

Install a recent rust version ([rustup](https://rustup.rs/) is recommended) and in the ``payany`` folder run:

```
cargo build --release
```

After that the binary will be here: ``target/release/payany``

Note: Release binaries use the `optimized` profile.


# Documentation

**payany** uses clearnet connections for LNURL lookups by default. If you set `proxy` and `always-use-proxy=true` in CLN, **payany** routes all LNURL lookups through that proxy. `.onion` LNURL addresses always use CLN's `proxy`, even when `always-use-proxy` is `false`. CLN handles BIP353 DNS lookups and BOLT12 offers directly (`xpay`, `fetchbip353`, and `fetchinvoice`).

When using **pay**/**xpay**/**renepay** combined with **payany** and lightning payment methods that don't have a specific **amount_msat** set you are required to set the **amount_msat** argument in **pay**/**xpay**/**renepay**. This is for fetching/checking the invoice against your intended **amount_msat** to pay. **payany** also adds a new argument to **pay**/**xpay**/**renepay** called **message** (at the last position). It is an optional message you intend to send to the payee. This is either put in the **comment** field for LNURL based methods or in the **payer_note** for bolt12 based methods.

Using **pay**/**xpay**/**renepay** with **payany** enables you to use them like this:

`lightning-cli xpay user@domaster.com 10000`

`lightning-cli pay user@domaster.com 10000`

`lightning-cli renepay user@domaster.com 10000`

When using the **message** argument it's usually easier to use the key=value format since **message** is in the last position of all the arguments of **pay**/**xpay**/**renepay** (and there are also **dev_** arguments not listed in the documentation!):

`lightning-cli xpay invstring=user@domaster.com amount_msat=10000 message="thanks for the item"`

`lightning-cli pay bolt11=user@domaster.com amount_msat=10000 message="thanks for the item"`

`lightning-cli renepay invstring=user@domaster.com amount_msat=10000 message="thanks for the item"`

:warning:**payany** will set ``xpay-handle-pay`` to ``false``, see ``payany-xpay-handle-pay`` option

## Options

The budget options will prevent payment commands shipped with CLN (**pay**/**xpay**/**renepay**) from exceeding a certain budget in a certain time window. Only **pay**/**xpay**/**renepay** are being checked against the budget you can set. ``withdraw`` or ``fundchannel`` with ``push_msat`` shenanigans are **NOT** checked. These options are intended to be used in combination with a rune similar to this:

``lightning-cli createrune -k restrictions='[["method^list", "method^get", "method=newaddr", "method=invoice", "method=sql", "method=decode", "method=fetchinvoice", "method=pay", "method=xpay", "method=renepay"],["method/listdatastore"]]'`` 

You must also **NOT** allow ``setconfig`` since you can dynamically adjust the budget options during runtime. I would also use ``important-plugin=/path/to/payany`` to load it. 

- ``payany-budget-per`` If you want to set a budget for payments this is the rolling time window in which all payments (including fees, excluding self-payments) will be summed up and compared to ``payany-budget-amount-msat``. Valid time units are: ``seconds``, ``minutes``, ``hours``, ``days``, ``weeks`` and various abbreviations of them. Default is not set (unrestricted spending)
- ``payany-budget-amount-msat`` If you want to set a budget for payments this is the amount in msat (including fees, excluding self-payments) you want to be able to spend in your rolling time window set by ``payany-budget-per``. Default is not set (unrestricted spending)

Example if you want your node to only be able to spend 100.000 sats per week: ``payany-budget-per=1week`` and ``payany-budget-amount-msat=100000000``

- ``payany-xpay-handle-pay`` If you want to let ``xpay`` handle ``pay`` you would usually set ``xpay-handle-pay`` but only one plugin is allowed to modify rpc commands so ``payany`` has to take over this job since it is already modifying rpc commands to both ``pay`` and ``xpay`` when fetching invoices for static lightning payment addresses. Default is `false`

- ``payany-strict-lnurl`` Adhere strictly to ``LUD-06`` and ``LUD-16`` (concerning metadata checks). Mostly for testing. Since a lot of big lnurl services don't do this, this mode is disabled by default so you will not get an error and instead a log entry. Default is ``false``

## Supported static lightning payment addresses:

- [bolt12](https://github.com/lightning/bolts/blob/master/12-offer-encoding.md) offers
- [BIP353](https://github.com/bitcoin/bips/blob/master/bip-0353.mediawiki) lightning addresses (CLN resolves these with `xpay` or `fetchbip353`)
- LNURL lightning addresses and strings: [LUD-06](https://github.com/lnurl/luds/blob/luds/06.md), [LUD-12](https://github.com/lnurl/luds/blob/luds/12.md), [LUD-16](https://github.com/lnurl/luds/blob/luds/16.md)


## Methods
Use this command to fetch an LNURL invoice without paying it:
* **payany** *invstring* *amount_msat* [*message*]
    * Returns the *invoice* for a bech32 LNURLP string or an LNURL lightning address. Returns BOLT12 offers and regular invoices unchanged. Use CLN's `fetchinvoice` or `fetchbip353` for BOLT12 offers and BIP353 addresses.
    * ***invstring***: the address you want to pay e.g. `user@domaster.com` or `LNURL1DP6[..]6C72PP7X`
    * ***amount_msat***: the amount in msat to pay. Required for LNURL and LN-address lookups.
    * ***message***: an optional message for the payee. **payany** sends it in the `comment` field for LNURL requests.

