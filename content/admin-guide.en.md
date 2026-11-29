# Crovus — administrator guide

Version 1.0. For the administrator who installs and sets up Crovus. Questions: AmusedCrow support, info@amusedcrow.com.

Crovus was previously called GearTrack. Installing Crovus replaces an existing GearTrack installation; the old data stays in the old folder (`C:\ProgramData\GearTrack` or `C:\ProgramData\UitgifteRS`, `/var/lib/geartrack` or `/Library/Application Support/GearTrack`). To keep it, copy it to the Crovus folder as in chapter 10.2.

## 1. What Crovus is

Crovus records which equipment you issue to which employee and get back. The employee signs an agreement; it becomes a PDF on your letterhead.

- One program running as a service, with the database (SQLite) built in. No separate database server.
- One installation per location. Works without internet; only the employee sync needs a connection.
- Used from the browser: PC, tablet or phone.
- Roles: **administrator**, **issuer** and **read-only**.

## 2. Preparation

| What | Notes |
|---|---|
| Server | Windows Server (tested on 2022), Debian 12 or newer (amd64) or macOS on Apple Silicon. Disk usage grows with the number of PDFs; keep a few GB free. |
| Port | 8443 (HTTPS) by default. Open it in the firewall for the issuers' PCs and tablets. |
| Certificate | A certificate from your own CA or a public CA, so browsers don't warn. Without one, Crovus creates its own (the browser warns). |
| Directory | Active Directory over LDAPS (port 636), or Microsoft Entra ID (outbound HTTPS to Microsoft). Choose one source. |
| Backup | A network share or folder the service account can write to. |
| Printer | Installed locally on the server and tested from the operating system. |

## 3. Installation

The installers are not digitally signed (yet). Your operating system therefore warns once. Check the SHA-256 of the file against the value you received from AmusedCrow.

### 3.1 Windows Server

1. Right-click `Crovus-<version>-windows-x64.msi` > **Properties** > tick **Unblock** if the option is there.
2. Double-click the MSI. If you see "Windows protected your PC" (SmartScreen): **More info** > **Run anyway**.
3. Follow the wizard. Crovus goes to `C:\Program Files\AmusedCrow\Crovus`, its data to `C:\ProgramData\Crovus`.
4. The **Crovus** service starts automatically, also after a reboot. The installer adds a firewall rule "Crovus" for ports 8443 and 80 (private and domain profiles). If you choose another port, adjust the rule.
5. Open **Start > AmusedCrow > Crovus** or `https://localhost:8443`.

### 3.2 Debian

```
sudo apt install ./crovus_<version>_amd64.deb
```

- Also installs `qpdf` and `cups-client` from your Debian sources (the server needs an apt source or mirror).
- Service: `systemctl status crovus`. Config: `/etc/crovus/config.toml`. Data: `/var/lib/crovus`.
- Port 8443 in use? Set a free port in `[server] listen` and run `sudo systemctl restart crovus`.

### 3.3 macOS (Apple Silicon)

1. Double-click `Crovus-<version>-macos-arm64.pkg`. If macOS blocks it: open **System Settings > Privacy & Security** and click **Open Anyway**.
2. Follow the installer. The service runs as a LaunchDaemon; data is in `/Library/Application Support/Crovus`, logs in `/Library/Logs/Crovus`.
3. Open **Applications > AmusedCrow > Crovus**.

Intel Macs are not supported in version 1.0.

### 3.4 First start

1. After installation **login is off** (open mode): anyone who opens the page is an administrator. A red bar warns about this.
2. Fill in the company name, location and default language under **Settings > General**. Without a company name the PDFs have gaps.
3. Create a local administrator under **Settings > Users** with a password of at least 12 characters.
4. Then turn on **Login required**. **In production, login must always be on.** From then on you log in with that administrator.

Emergency account from the command line (password via input, not stored in history):

- Windows (as administrator): `"C:\Program Files\AmusedCrow\Crovus\crovus.exe" create-admin admin --config C:\ProgramData\Crovus\config.toml`, type the password and Enter.
- Debian: see `/usr/share/doc/crovus/README.Debian`.

## 4. HTTPS certificate

1. Put the certificate (with intermediates) and the key as PEM files on the server, for example in `<data folder>\tls\`.
2. In `config.toml` under `[server]` set `tls_cert = "...cert.pem"` and `tls_key = "...key.pem"`.
3. Restart the service (Windows: `Restart-Service Crovus`; Debian: `systemctl restart crovus`; macOS: `sudo launchctl kickstart -k system/com.amusedcrow.crovus`).
4. Renew the certificate before it expires and restart again.

To redirect `http://` to `https://`, set `http_redirect_port = 80`.

## 5. Users and roles

| Role | Can |
|---|---|
| Administrator | Everything, including settings, users and import |
| Issuer | Issue, return, manage assets, labels |
| Read-only | View and export |

- **Local account:** username and password in Crovus. Always keep one local administrator as an emergency account.
- **AD account (LDAP):** under Settings > Users create a user of type **LDAP** with the same username as in AD, and choose the role. AD checks the password. Crovus does not read AD groups: you set the role per user.
- After 5 failed attempts, login for that account is blocked for 15 minutes.

## 6. Connecting employees

Choose one source under **Settings > Synchronisation**. Employees are only read and stored locally: issuing keeps working when the directory is briefly unavailable.

### 6.1 Active Directory (LDAPS)

| Field | Example |
|---|---|
| Server URL | `ldaps://dc01.company.local:636` |
| Bind account | a read-only account, e.g. `CN=svc-crovus,OU=Service,DC=company,DC=local` |
| Bind password | stored encrypted |
| Search base | the OU with employees, e.g. `OU=Staff,DC=company,DC=local` |
| Filter | all persons by default; narrow it to e.g. one OU or group |
| Login format | `{username}` or `COMPANY\{username}` or `{username}@company.local` |

- The server certificate must be trusted by the machine Crovus runs on (your internal CA in the operating system's certificate store). "Do not verify server certificate" is for testing only.
- Click **Save and test connection**, then **Sync now**.

### 6.2 Microsoft Entra ID

1. Entra admin center > **App registrations** > **New registration** (name "Crovus", single tenant).
2. **API permissions** > Microsoft Graph > **Application permissions** > `User.Read.All`. Note: not **Delegated permissions**. Those are for SSO sign-in; the sync runs without a user and needs the application permission.
3. **Grant admin consent** (requires a global administrator or application administrator; arrange this early).
4. **Certificates & secrets** > new client secret. Note the expiry date.
5. Enter the tenant ID, client ID and secret in Crovus, test and sync.

Renew the secret before it expires, or the sync stops (issuing keeps working).

### 6.3 Behaviour

- Disabled or removed accounts move to **Left the company**. Anyone who still has equipment shows up there right away.
- If the sync fails, Crovus tells administrators and keeps working with the last data.

## 7. Assets, import and labels

- Standard types are included; create your own types with custom fields under **Settings > Asset types**.
- **Import** (Settings > Import): upload an Excel or CSV file, map the columns, review the error report and confirm. You can import again after fixing the file.
- **Labels:** under Labels you assign tags to assets without one and print A4 label sheets or to a label printer (settings under Settings > Labels).
- Scanners act as a keyboard: put the cursor in the scan field and scan.

## 8. Agreements, letterhead and printing

- **Agreements** (Settings > Agreements): the included texts are drafts; have them legally reviewed before use. You can add your own texts per language. Every PDF keeps the text that applied at that moment.
- **Letterhead** (Settings > Letterhead): upload one PDF for page 1 and one for page 2 onwards (A4, one page, not protected). Leave room in the middle. Check the result with **Preview**.
- **Printer** (Settings > Printer): choose a printer on the server, or leave it empty for the default printer. If printing fails, the PDF is kept.

## 9. Language and retention

- Default language of the installation under Settings > General; each user can choose their own. Available: English, Dutch, German.
- **Retention** (Settings > General): after how many days the data of leavers who returned everything is removed, with their issues, returns and PDFs; older audit entries too. 0 = never. Align this with your privacy policy.
- The **audit log** shows every change with who and when.

## 10. Backup and restore

### 10.1 Backup

In `config.toml`:

```
[backup]
target_dir = "\\\\nas\\backup\\crovus"   # or /mnt/backup/crovus
time = "02:30"
keep = 14
```

Restart the service. Every night a copy of the database (`crovus-YYYYMMDD-hhmmss.db`) plus the `documents` and `letterhead` folders goes to the target folder. If a backup fails, administrators see a notice. `crovus backup-now --config <path>` makes one right away.

**Keep `secret.key` separately.** This file in the data folder encrypts the LDAP password and the Entra secret. It is deliberately not in the backup. Copy it once to a safe place (for example a password vault or an encrypted USB drive).

### 10.2 Restore

1. Install Crovus (the same version) on the server, or use the existing server.
2. Stop the service.
3. Put back into the data folder: the latest `crovus-*.db` as `crovus.db` (delete any `crovus.db-wal` and `crovus.db-shm`), and the `documents` and `letterhead` folders.
4. Put back `secret.key`. If you don't have it, re-enter the LDAP password or Entra secret under Settings > Synchronisation after starting.
5. Debian: `sudo chown -R crovus:crovus /var/lib/crovus`. macOS: `sudo chown -R _crovus "/Library/Application Support/Crovus"`.
6. Start the service and check: log in, **Sync now**, open an existing document and **Verify** (SHA-256 matches), and a test issue.

Practise restoring regularly on a test machine.

## 11. Updating and rolling back

1. Make a backup first (`backup-now`) and check it.
2. Install the new version over the old one (MSI, `apt install ./...deb` or the pkg). Data and settings stay; the database is updated automatically.
3. Check: log in, an issue, PDF and printer.

**Rolling back:** stop the service, install the previous version, restore the backup from before the update (chapter 10.2). An updated database does not always work with an older version, so always restore the old backup.

## 12. Security

- Login on in production, with personal accounts. Don't share accounts.
- Your own certificate (chapter 4). Keep the operating system up to date.
- Only the service and administrators have rights to the data folder.
- Passwords are stored hashed; the LDAP password and Entra secret encrypted with `secret.key`.

## 13. Troubleshooting

| Problem | Solution |
|---|---|
| Page does not open | Is the service running? Is the port free and open in the firewall? Check the logs. |
| Browser warns about the certificate | Install your own certificate (chapter 4). |
| Sync fails | Test connection under Settings > Synchronisation. Often: certificate not trusted, firewall, expired Entra secret. |
| PDF without letterhead | Upload the letterhead again; check it is a plain, unprotected A4 PDF. |
| Printer does nothing | Test the printer from the operating system. The PDF is kept and can be downloaded. |
| Slow at peak times | Exclude the data folder from the virus scanner; check disk space. |

**Logs:** Windows `C:\ProgramData\Crovus\logs`; Debian `/var/lib/crovus/logs` and `journalctl -u crovus`; macOS `/Library/Logs/Crovus` and `/Library/Application Support/Crovus/logs`.

For a support request: version (at the bottom of the login page), time and the log file of that day. Don't send personal data.
