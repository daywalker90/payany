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
  <tr>
    <td>
      <a href="https://github.com/daywalker90/payany/actions/workflows/latest_v26.12.yml">
        <img src="https://github.com/daywalker90/payany/actions/workflows/latest_v26.12.yml/badge.svg?branch=master">
      </a>
    </td>
    <td>
      <a href="https://github.com/daywalker90/payany/actions/workflows/master_v26.12.yml">
        <img src="https://github.com/daywalker90/payany/actions/workflows/master_v26.12.yml/badge.svg?branch=master">
      </a>
    </td>
  </tr>
</table>


# payany
`payany` is a [CLN](https://github.com/ElementsProject/lightning) plugin that extends CLN's `pay`, `xpay`, and `renepay` commands. It automatically fetches invoices for static Lightning payment addresses. You can also set a spending budget for `pay`, `xpay`, and `renepay` over a rolling time window.

To receive payments with LNURL or a Lightning address and optional Zap support, see [clnaddress](https://github.com/daywalker90/clnaddress).

- **[Installation](#installation)**
- **[Building](#building)**
- **[Documentation](#documentation)**

# Installation
For general plugin installation steps, see the CLN plugins repository [README.md](https://github.com/lightningd/plugins/blob/master/README.md#Installation).

Download release binaries from the [release](https://github.com/daywalker90/payany/releases) page for these platforms:
* `x86_64-linux`
* `armv7-linux` (Raspberry Pi 32-bit)
* `aarch64-linux` (Raspberry Pi 64-bit)
* `universal-apple-darwin` (macOS)

To check your system architecture, run `uname -m`.

# Building
You can build the plugin from source instead of using a release binary.

1. Clone the repository:

   ```
   git clone https://github.com/daywalker90/payany.git
   ```

2. Install a recent Rust toolchain (we recommend [rustup](https://rustup.rs/)).
3. In the `payany` folder, run:

   ```
   cargo build --release
   ```

Cargo writes the compiled binary to `target/release/payany`.

Note: Release binaries use the `optimized` profile.


# Documentation

`payany` uses clearnet connections for LNURL lookups by default. If you set `proxy` and `always-use-proxy=true` in CLN, `payany` routes all LNURL lookups through that proxy. `.onion` LNURL addresses always use CLN's `proxy`, even when `always-use-proxy` is `false`. CLN handles BIP353 DNS lookups and BOLT12 offers directly (`xpay`, `fetchbip353`, and `fetchinvoice`).

When a payment method has no fixed amount, you must set the `amount_msat` argument in `pay`, `xpay`, or `renepay`. `payany` uses `amount_msat` to fetch the invoice and verify its amount.

`payany` also adds an optional `message` argument in the last position of `pay`, `xpay`, and `renepay`. Use `message` to send a note to the payee. `payany` puts `message` in the `comment` field for LNURL payments and in `payer_note` for BOLT12 payments.

With `payany`, you can run `pay`, `xpay`, and `renepay` with static addresses:

`lightning-cli xpay user@domaster.com 10000`

`lightning-cli pay user@domaster.com 10000`

`lightning-cli renepay user@domaster.com 10000`

When you pass `message`, use the `key=value` format. `message` is in the last argument position of `pay`, `xpay`, and `renepay`, after undocumented `dev_` arguments:

`lightning-cli xpay invstring=user@domaster.com amount_msat=10000 message="thanks for the item"`

`lightning-cli pay bolt11=user@domaster.com amount_msat=10000 message="thanks for the item"`

`lightning-cli renepay invstring=user@domaster.com amount_msat=10000 message="thanks for the item"`

:warning: `payany` sets `xpay-handle-pay` to `false`. See the `payany-xpay-handle-pay` option below.

## Options

The budget options limit how much CLN's `pay`, `xpay`, and `renepay` commands can spend in a rolling time window. `payany` checks only `pay`, `xpay`, and `renepay` against the budget. It does **NOT** check other commands such as `withdraw` or `fundchannel` with `push_msat`.

Use these options with a rune like this:

`lightning-cli createrune -k restrictions='[["method^list", "method^get", "method=newaddr", "method=invoice", "method=sql", "method=decode", "method=fetchinvoice", "method=pay", "method=xpay", "method=renepay"],["method/listdatastore"]]'`

Do **NOT** allow `setconfig` in that rune because `payany` allows dynamic budget updates at runtime. Load the plugin with `important-plugin=/path/to/payany`.

- `payany-budget-per`: Rolling time window for the payment budget. `payany` sums all payments in this window, including fees and excluding self-payments, and compares the total to `payany-budget-amount-msat`. Valid time units are `seconds`, `minutes`, `hours`, `days`, `weeks`, and short forms (`s`, `sec`, `m`, `min`, `h`, `d`, `w`). Default: unset (unrestricted spending).
- `payany-budget-amount-msat`: Maximum amount in msat that `pay`, `xpay`, and `renepay` can spend in the `payany-budget-per` window. This limit includes fees and excludes self-payments. Default: unset (unrestricted spending).

Example: To limit your node to 100,000 sats per week, set `payany-budget-per=1week` and `payany-budget-amount-msat=100000000`.

- `payany-xpay-handle-pay`: Convert `pay` commands to `xpay` commands. CLN allows only one plugin to modify an RPC command. Because `payany` already modifies `pay` and `xpay`, it disables CLN's `xpay-handle-pay` option and handles the conversion itself. Default: `false`.
- `payany-strict-lnurl`: Enforce strict `LUD-06` and `LUD-16` metadata checks. Use this option mainly for testing. Many LNURL services fail these checks, so `payany` logs a message instead of returning an error when this option is `false`. Default: `false`.

## Supported static Lightning payment addresses

- [BOLT12](https://github.com/lightning/bolts/blob/master/12-offer-encoding.md) offers
- [BIP353](https://github.com/bitcoin/bips/blob/master/bip-0353.mediawiki) Lightning addresses (CLN resolves these with `xpay` or `fetchbip353`)
- LNURL Lightning addresses and strings: [LUD-06](https://github.com/lnurl/luds/blob/luds/06.md), [LUD-12](https://github.com/lnurl/luds/blob/luds/12.md), [LUD-16](https://github.com/lnurl/luds/blob/luds/16.md)


## Methods
Use this command to fetch an LNURL invoice without paying it:
* `payany` `invstring` `amount_msat` [`message`]
    * Returns the `invoice` for a bech32 LNURLP string or an LNURL Lightning address. Returns BOLT12 offers and regular invoices unchanged. Use CLN's `fetchinvoice` or `fetchbip353` for BOLT12 offers and BIP353 addresses.
    * `invstring`: Address to pay, for example `user@domaster.com` or `LNURL1DP6[..]6C72PP7X`.
    * `amount_msat`: Amount in msat to pay. Required for LNURL and Lightning address lookups.
    * `message`: Optional message for the payee. `payany` sends it in the `comment` field for LNURL requests.

