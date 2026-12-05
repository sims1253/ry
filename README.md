![Hand-painted ry banner with rye stalks and watercolor washes](assets/branding/ry-banner.webp)

[![CI](https://github.com/sims1253/ry/actions/workflows/ci.yml/badge.svg)](https://github.com/sims1253/ry/actions/workflows/ci.yml)

<img align="right" src="assets/branding/ry-logo.webp" alt="Hand-painted ry logo with rye stalks inside a circle" width="160" height="160">

`ry` is a static checker for R, written in Rust. It checks your project for
likely bugs before you run it: incompatible types, missing data frame columns,
unbound variables, invalid function calls, and more.

ry focuses on types and scope. Use it alongside `air` for formatting and
`lintr` for style checks. It uses
[tree-sitter-r](https://github.com/r-lib/tree-sitter-r) and takes inspiration
from [ty](https://github.com/astral-sh/ty).

The logo and banner were painted by my [lovely mom](https://www.artandfun.net/)

<br clear="right">

## Install

On Linux and macOS, install the latest release with:

``` sh
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/sims1253/ry/releases/latest/download/ry-cli-installer.sh | sh
```

On Arch Linux, you can also install a community-maintained AUR package:
[`ry-bin`](https://aur.archlinux.org/packages/ry-bin) uses the release binary,
while [`ry`](https://aur.archlinux.org/packages/ry) builds from source.

On Windows PowerShell:

``` powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/sims1253/ry/releases/latest/download/ry-cli-installer.ps1 | iex"
```

You can also download [release archives](https://github.com/sims1253/ry/releases)
or [build from source](docs/usage.md#building-from-source).

## Quickstart

Save this as `demo.R`:

```r
x <- "a" + 1L
d <- data.frame(mpg = c(21, 22.8), disp = c(160, 160))
mean(d$dispp)
```

Run the checker:

```sh
ry check demo.R
```

ry reports RY040 for the arithmetic on a character value and RY060 for
`dispp`, listing the available columns: `mpg` and `disp`.

To check a project, run `ry check .`. It collects `.R` and `.r` files
recursively and exits with a nonzero status when it finds an error.
Use `ry check --error-on-warning .` to fail on warnings too.

Configure packages, runtime globals, excluded paths, and rule settings in
[`ry.toml`](docs/configuration.md). For an existing codebase, use a
[baseline](docs/configuration.md#confidence-tiers-and-baselines) to check only
new findings.

Package signatures come from the bundled
[r-typeshed](https://github.com/sims1253/r-typeshed) stubs. Dynamic R code and
missing signatures can produce false positives or missed bugs. See
[package handling](docs/usage.md#package-awareness) and
[known limits](docs/usage.md#known-limits).

## CI

ry needs no dedicated action. In GitHub Actions, run the installer and then
`ry check`; the installer puts `ry` on the `PATH` of later steps:

```yaml
name: ry
on: [push, pull_request]

jobs:
  ry:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v7
      - name: Install ry
        run: |
          curl --proto '=https' --tlsv1.2 -LsSf \
            https://github.com/sims1253/ry/releases/latest/download/ry-cli-installer.sh | sh
      - run: ry check --output-format github .
```

`--output-format github` shows findings as annotations on the pull request.
To keep CI from changing when a new ry is released, replace
`latest/download` with `download/v<version>`. See [CI](docs/usage.md#ci) for
GitLab and JUnit output and a pre-commit hook.

## Editors

Install **ry** from the
[VS Code Marketplace](https://marketplace.visualstudio.com/items?itemName=scholzmx.ry-checker)
or Positron's Open VSX gallery. The extension bundles the checker and provides
diagnostics, inferred type hints, hover, quick fixes, and suppression actions.

See the [VS Code / Positron guide](editors/code/README.md) for settings and the
[editor setup instructions](docs/usage.md#editors) for Zed and other LSP clients.

## Reference and contributing

- [Usage](docs/usage.md): package handling, data masking, CI, and editors.
- [Inferred types](docs/types.md): inspect bindings with `ry dump-types`.
- [Structured facts](docs/facts.md): versioned scope snapshots and opt-in reference facts for tooling.
- [Rules](docs/rules.md): diagnostic codes and default severities.
  Run `ry explain rule RY040` for one rule or `ry explain rule` for all rules.
- [Changelog](CHANGELOG.md): release notes and upgrade guidance.
- [Contributing](CONTRIBUTING.md): build checks, fixtures, and typeshed updates.
