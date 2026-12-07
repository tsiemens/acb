# acb JSON output (`--format json`)

`acb --format json` prints a single JSON document to stdout, for use by scripts
and tools (e.g. `jq`). This file is the reference for that document. It is also
printed by `acb --help-json`.

```sh
acb --format json txs.csv | jq '.aggregate_gains.by_year'
```

Schema version: **1**

## Conventions

- All decimal values are JSON **strings**, at full precision, and normalized
  (no trailing zeros, e.g. `"100"`, not `"100.000000"`). `--print-full-values`
  has no effect on JSON output.

  Strings are used because most JSON parsers (e.g. JavaScript's `JSON.parse`,
  Python's `json` by default, and `jq` when doing arithmetic) read JSON numbers
  as binary floating point, which can silently lose exactness. Since these are
  tax values, the exact decimal is preserved, and the consumer chooses how to
  convert it (e.g. Python's `Decimal(s)`, or `tonumber` in `jq` when float
  precision is acceptable).
- Dates are `"YYYY-MM-DD"` strings.
- Monetary values are in the local currency (CAD, see `local_currency`), unless
  they are inside an `fx` or `commission_fx` object.
- A value which does not apply is `null`. Keys are never omitted (except for
  the keys of the other report kind, see below), so `jq` paths are stable.
- Ordering is deterministic: securities are sorted by name, rows are in
  calculation order, years ascend, and affiliates are sorted by name.
- The output is pretty-printed, with a trailing newline.

## Versioning

`schema_version` is an integer, which is incremented on breaking changes.

- Adding fields, or new values to enum-like string fields (e.g. `action`,
  `capital_gain_source`), is not a breaking change. Consumers should ignore
  unknown keys and handle unknown values.
- Removing or renaming a field, or changing a field's type or meaning, is a
  breaking change.

`acb_version` is the version of `acb` which wrote the document.

## Top level

```jsonc
{
  "schema_version": 1,
  "acb_version": "0.26.12",
  "report": "transactions",         // or "holdings"
  "local_currency": "CAD",
  "filters": <Filters>,

  // Only when report == "transactions":
  "securities": [ <Security> ],
  "aggregate_gains": <Gains>,
  "total_costs": <TotalCosts> | null,

  // Only when report == "holdings" (with --holdings-as-of):
  "as_of": "2025-06-30",
  "holdings": [ <Holding> ],

  // Always:
  "errors": [ <Issue> ],
  "warnings": [ <Issue> ]
}
```

- `report`: which kind of report this is. The keys of the other kind are left
  out (rather than null).
- `filters`: an echo of the render filters (see below).
- `errors`: if non-empty, some or all results can't be trusted. This includes a
  copy of every security's `errors`. Check this rather than the exit code.
- `warnings`: problems which don't stop processing, but may make results
  wrong. Currently, these are only duplicate transactions (see
  [Issues](#issues-errors-and-warnings)). They are also printed to stderr, as
  are other warnings (e.g. unrecognized CSV columns), which are not included
  here. Warnings are not affected by the render filters.

### Filters

```jsonc
<Filters> = {
  "affiliate": "Spouse" | null,     // --affiliate
  "security": "ZEQT|VFV" | null,    // --security (the regex)
  "from_date": "2024-01-01" | null, // --from-date, or --year
  "to_date": "2024-12-31" | null    // --to-date, or --year
}
```

Filters only affect what is reported. ACB is always calculated from all
transactions.

## Transactions report

### Security

```jsonc
<Security> = {
  "security": "FOO",
  "rows": [ <Row> ],
  "capital_gains": <Gains>,         // by_affiliate is null
  "errors": [ <Issue> ]
}
```

- `rows`: if `errors` is non-empty, these are the rows up to the error.
- `capital_gains`: the gains of this security's rows (the text table's footer).
  Zero if the security has errors.

### Row

One row per transaction (as in the text table).

```jsonc
<Row> = {
  "security": "FOO",
  "trade_date": "2024-03-01",
  "settlement_date": "2024-03-04",
  "action": "Buy",
  "affiliate": "Default (R)",
  "registered": true,
  "display_only": false,
  "shares": "100" | null,
  "amount": "1351.2" | null,
  "amount_per_share": "13.512" | null,
  "fx": <Fx> | null,
  "commission": "6.75" | null,
  "commission_fx": <CommissionFx> | null,
  "acb_of_sale": "900" | null,
  "capital_gain": "-12.5" | null,
  "capital_gain_source": "disposition" | "distribution" | "summary" | null,
  "superficial_loss": <SuperficialLoss> | null,
  "split": <Split> | null,
  "share_balance": "7399",
  "all_affiliates_share_balance": "7406",
  "acb_delta": "1357.95" | null,
  "total_acb": "8950.1" | null,
  "acb_per_share": "1.21" | null,
  "memo": "raw memo"
}
```

| Field | Description |
|-------|-------------|
| `security` | The security (repeated in each row, for easy flattening). |
| `trade_date`, `settlement_date` | Dates of the transaction. The settlement date determines the tax year. |
| `action` | The CSV action token: `Buy`, `Sell`, `RoC`, `RiCGDist`, `RiDiv`, `CGDiv`, `SfLA`, `Split`, `SummaryGain`, `Balance`. |
| `affiliate` | The affiliate's display name, as in the text output (e.g. `Default`, `Spouse (R)`). |
| `registered` | Whether the affiliate is registered (e.g. RRSP/TFSA). ACB is not tracked for registered affiliates, so `total_acb`, `acb_per_share`, `acb_delta`, `acb_of_sale` and `capital_gain` are null. |
| `display_only` | True for rows which are not real transactions: the opening balance rows added by `--from-date`/`--year` (one per affiliate with a position, dated the day before the start). Don't sum these. |
| `shares` | Depends on the action (see below). |
| `amount` | The total amount of the transaction, in the local currency. |
| `amount_per_share` | The amount per share, in the local currency. |
| `fx` | Only when the transaction is in another currency. See Fx. |
| `commission` | In the local currency. Null when zero. |
| `commission_fx` | Only when the commission is in another currency. See CommissionFx. |
| `acb_of_sale` | The ACB of the shares sold (Sell only). |
| `capital_gain` | The allowable capital gain (or loss, if negative), after any superficial loss. |
| `capital_gain_source` | Where `capital_gain` comes from (null when it is null): `disposition` (a Sell), `distribution` (a capital gains distribution, which should appear on a T-slip; `(T)` in text), or `summary` (carried forward from a summarized period; `(S)` in text). |
| `superficial_loss` | Only for a Sell with a superficial loss. See SuperficialLoss. |
| `split` | Only for a Split. See Split. |
| `share_balance` | This affiliate's share balance after the transaction. |
| `all_affiliates_share_balance` | The share balance of all affiliates combined, after the transaction. |
| `acb_delta` | The change in this affiliate's total ACB. Null when the text shows `-` (Split, SummaryGain, Balance, a CGDiv with no change, or registered). |
| `total_acb` | This affiliate's total ACB after the transaction. Null for registered. |
| `acb_per_share` | This affiliate's ACB per share after the transaction. Null if the share balance is zero, or for registered. |
| `memo` | The memo, as given in the input (not wrapped). |

`shares` by action:

| Action | `shares` |
|--------|----------|
| `Buy`, `Sell`, `Balance` | The shares in the transaction. |
| `RoC`, `RiCGDist`, `RiDiv`, `CGDiv` | The shares held (the basis of the amount). |
| `Split` | The change in the share balance. |
| `SfLA` | The shares affected, or null if the adjustment was given as a total. |
| `SummaryGain` | null |

`amount` by action: for `SummaryGain`, it is the gain or loss carried forward.
For `Balance`, it is the total ACB of the position (null for registered).
`amount_per_share` is null for `SummaryGain` and `Balance`.

### Fx

```jsonc
<Fx> = {
  "currency": "USD",
  "rate": "1.3512",                 // multiply by this to get the local currency
  "amount": "1000",                 // in `currency`
  "amount_per_share": "10" | null   // in `currency`
}
```

### CommissionFx

```jsonc
<CommissionFx> = {
  "currency": "USD",
  "rate": "1.3512",
  "amount": "5"                     // in `currency`
}
```

### SuperficialLoss

```jsonc
<SuperficialLoss> = {
  "amount": "-40",                  // the superficial (denied) part of the loss
  "ratio": "0.5",
  "ratio_numerator": "50",
  "ratio_denominator": "100",
  "partial": true,
  "forced": false,
  "potentially_over_applied": false
}
```

| Field | Description |
|-------|-------------|
| `amount` | The superficial (denied) part of the loss. Negative. `capital_gain` already excludes it. |
| `ratio`, `ratio_numerator`, `ratio_denominator` | The portion of the sold shares the loss applies to (shares reacquired / shares sold). |
| `partial` | Whether `ratio` is less than 1. |
| `forced` | Whether the superficial loss was specified in the input with force (`!` in text). |
| `potentially_over_applied` | Whether the superficial loss was potentially over-applied (`[1]` in text). See [Superficial Losses](https://github.com/tsiemens/acb/wiki/Superficial-Losses). |

### Split

```jsonc
<Split> = {
  "ratio": "2-for-1",
  "factor": "2"                     // the share balance is multiplied by this
}
```

### Gains

```jsonc
<Gains> = {
  "total": "1234.56",
  "total_label": "Since inception",
  "by_year": [ <YearTotal> ],
  "by_affiliate": [ <AffiliateGains> ] | null
}

<YearTotal> = { "year": 2023, "total": "123.45" }

<AffiliateGains> = {
  "affiliate": "Default",
  "total": "1000",
  "by_year": [ <YearTotal> ]
}
```

| Field | Description |
|-------|-------------|
| `total` | The total of the reported rows' capital gains. |
| `total_label` | `Since inception`, or `Total since <date>` when `--from-date`/`--year` excludes earlier rows. |
| `by_year` | The total per tax year (by settlement date). Only years with gains. |
| `by_affiliate` | In `aggregate_gains` only (null per security). The gains of each non-registered affiliate with any gains, since taxes are per person. Affiliates are named without the registered suffix. |

`aggregate_gains` is the sum of all reported securities' gains, except those
with errors.

### TotalCosts

Only with `--total-costs` (otherwise `total_costs` is null).

```jsonc
<TotalCosts> = {
  "daily": [ <DailyCost> ],
  "yearly_max": [ <YearlyMaxCost> ],
  "notes": [ "..." ]
}

<DailyCost> = {
  "date": "2024-01-03",
  "total": "1500",
  "by_security": { "FOO": "1000", "BAR": "500" }
}

<YearlyMaxCost> = {
  "year": 2024,
  "date": "2024-06-03",             // the day of the year's max total
  "total": "2000",
  "by_security": { "FOO": "1500", "BAR": "500" }
}
```

| Field | Description |
|-------|-------------|
| `daily` | The total cost (ACB) of all securities, for each day it changed. |
| `yearly_max` | The day with the highest total cost of each year. |
| `by_security` | The cost of each security on that day. |
| `notes` | Transactions which were ignored (e.g. registered affiliates). |

## Holdings report

With `--holdings-as-of DATE`.

```jsonc
"as_of": "2025-06-30",
"holdings": [ <Holding> ]

<Holding> = {
  "security": "FOO",
  "affiliate": "Default (R)",
  "registered": true,
  "shares": "7",
  "total_acb": "70" | null,
  "acb_per_share": "10" | null,
  "last_settlement_date": "2016-01-05"
}
```

One per security and affiliate with a non-zero share balance (or ACB) as of the
end of `as_of` (by settlement date). `total_acb` and `acb_per_share` are null
for registered affiliates. `last_settlement_date` is the settlement date of the
affiliate's last transaction in the security, on or before `as_of`.

## Issues (errors and warnings)

```jsonc
<Issue> = {
  "scope": "global" | "security",
  "security": "FOO" | null,
  "affiliate": "Spouse" | null,
  "date": "2024-05-01" | null,
  "source": { "file": "txs.csv", "line": 5 } | null,
  "message": "..."
}
```

| Field | Description |
|-------|-------------|
| `scope` | `security`: the issue is about that security (for errors, its results can't be trusted). `global`: for errors, processing failed entirely (e.g. a CSV parse or FX rate load failure), and the results are empty. |
| `security` | The security, for `security` scope. |
| `affiliate` | The affiliate of the transaction, for warnings. Always null for errors. |
| `date` | The settlement date of the failing (or warned about) transaction, if known. |
| `source` | Where the transaction was read from, for warnings: the input `file` (as given on the command line, or `<stdin>`) and its 1-based `line` (the header is line 1). Always null for errors. |
| `message` | A human-readable message. |

### Duplicate transaction warnings

A warning is added for each set of rows (across all input files) which are
identical in every column, memo included. These usually come from loading
overlapping broker exports, which apply the same transactions more than once.
Real identical trades are possible, so all copies are still applied.

`source` is the first copy (in load order), and `message` lists the file and
line of every copy. Rows are compared after symbol renames from the config and
FX rate loading, and numbers are compared by value (`10` equals `10.00`).

To mark real identical trades as distinct, give them different memos. To
disable these warnings entirely, use `--no-dup-warnings`.

## Exit code

The exit code is the same as for the text output: it is 1 if processing failed
entirely (a `global` error), or if there are any errors in the holdings report.
Errors in individual securities in the transactions report do not change the
exit code, so check `errors`.

Usage errors (invalid arguments) are only printed to stderr, without a JSON
document.

## jq recipes

```sh
# Fail if there are any errors
acb --format json txs.csv | jq -e '.errors | length == 0'

# The latest share balance of each security (for all affiliates)
acb --format json txs.csv \
  | jq '.securities[] | {security, balance: .rows[-1].all_affiliates_share_balance}'

# Capital gains per year
acb --format json txs.csv | jq '.aggregate_gains.by_year[] | [.year, .total]'

# One person's capital gains in a year
acb --format json --year 2024 txs.csv \
  | jq '.aggregate_gains.by_affiliate[] | select(.affiliate == "Spouse")'

# All sells, flattened, without the opening balance rows
acb --format json --year 2024 txs.csv \
  | jq '[.securities[].rows[] | select(.display_only | not) | select(.action == "Sell")]'

# Current holdings
acb --format json --holdings-as-of today txs.csv \
  | jq '.holdings[] | [.security, .affiliate, .shares, .total_acb]'
```
