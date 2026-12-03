# Crovus

Crovus records which equipment an organisation issues to its employees and takes back. Laptops, phones, headsets, keys or any type you define. At the issue desk the employee signs an agreement on a tablet, phone or PC, and Crovus turns it into a PDF on your own letterhead.

Crovus is made by [AmusedCrow](https://amusedcrow.com/). It runs on your own server: one Rust binary with a built-in SQLite database, no cloud account and no per-user pricing.

## What it does

- **Issue and return** several items at once, with one signed agreement or a return receipt.
- **Signatures** on touch screens, or print and sign on paper and upload the scan later.
- **PDFs on your letterhead**: upload a first page and a continuation page; Crovus places the agreement on top.
- **Employees from Active Directory (LDAPS) or Microsoft Entra ID**, cached locally, so issuing keeps working offline. Leavers who still hold equipment show up on the dashboard.
- **Assets of any type** with custom fields, Excel/CSV import, labels with QR and Code 128, CSV export.
- **English, Dutch and German** for the interface and the documents.
- **Roles** (administrator, issuer, read-only), audit log, nightly backups.

## Install

Windows Server is the supported platform for version 1.0. Download the MSI from [Releases](../../releases), check the SHA-256 next to it, and follow the release notes. The installer is not code-signed yet, so Windows shows a SmartScreen warning once.

Important: a fresh installation starts **without login**. Keep it isolated from the network until you have created an administrator and turned on *Login required*. The release notes walk you through this.

Documentation: [administrator guide (EN)](content/admin-guide.en.md) · [beheerdershandleiding (NL)](content/admin-guide.nl.md) · quick guides for issuers in [EN](content/quick-guide.en.md), [NL](content/quick-guide.nl.md) and [DE](content/quick-guide.de.md).

Debian and macOS packages can be built from `packaging/`, but are not part of the 1.0 release.

## Try it locally

```bash
cargo run -p crovus -- run --demo
```

This starts a demo with sample data and prints the demo login. Building needs stable Rust, and `qpdf` on the PATH for letterhead PDFs.

## Agreement texts

The agreements in `content/agreements/` are **drafts and not legal advice**. Have them reviewed for your country before employees sign them, or add your own text under *Settings > Agreements*. Agreements are written in Markdown (bold, italic, headings, lists, tables).

## Support the project

Crovus is free to use. If it saves you time, you can support its development:

[![ko-fi](https://ko-fi.com/img/githubbutton_sm.svg)](https://ko-fi.com/amusedcrow)

or donate via [PayPal](https://paypal.me/mew00ds) or the Sponsor button on this page.

## Licence

Crovus is licensed under the [GNU Affero General Public License v3.0](LICENSE) (AGPL-3.0-only). Bundled third-party components keep their own licences; the Windows installer ships them in its `licenses` folder.
