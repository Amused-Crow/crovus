## Crovus {{VERSION}} voor Windows

**Download (Windows x64):** `{{MSI}}`
**SHA-256:** `{{SHA256}}`

Download Crovus alleen van deze AmusedCrow-release op GitHub. / Only download Crovus from this AmusedCrow release on GitHub.

### Installeren (Nederlands)

1. Download de MSI en controleer de checksum in PowerShell:
   `(Get-FileHash .\{{MSI}}).Hash` moet exact gelijk zijn aan de SHA-256 hierboven. **Wijkt hij af, installeer dan niet.**
2. De MSI is nog niet digitaal ondertekend. Windows toont daarom mogelijk "Windows heeft uw pc beveiligd" (SmartScreen):
   kies **Meer informatie** > **Toch uitvoeren**. Of hef vooraf de blokkering op: rechtsklik > **Eigenschappen** > **Blokkering opheffen**,
   of in PowerShell `Unblock-File .\{{MSI}}`. In beheerde omgevingen (AppLocker, WDAC, Intune) kan uitvoering zonder deze keuze
   geblokkeerd zijn; vraag dan je IT-beheerder om de MSI toe te staan.
3. **Eerst isoleren (open modus):** een verse installatie start zonder login, en dan is iedereen die Crovus bereikt beheerder.
   De installer zet een firewallregel voor poort 8443 en 80 op privé- en domeinnetwerken. Koppel de server daarom **vóór het
   installeren** los van het netwerk, of blokkeer inkomend verkeer op poort 8443 en 80 (IPv4 en IPv6) met een blokkeerregel,
   die voorgaat op de toestaanregel van de installer. Hef dat pas op na stap 6. Dit geldt ook voor een upgrade van een
   installatie die nog in open modus draait.
4. Dubbelklik de MSI en volg de wizard (beheerdersrechten nodig). De service **Crovus** start automatisch.
5. Open op de server zelf **Start > AmusedCrow > Crovus** of `https://localhost:8443`. De browser waarschuwt eerst voor het
   zelfgetekende certificaat; vervang dat later door een eigen certificaat (handleiding, hoofdstuk 4).
6. Ga direct naar **Instellingen > Gebruikers**: maak een beheerder met een wachtwoord van minstens 12 tekens, zet
   **Login verplicht** aan en controleer in een nieuw privévenster van de browser dat je moet inloggen. Hef nu pas de
   isolatie uit stap 3 op; Crovus is dan klaar voor gebruik op het netwerk.

**Bijwerken:** maak eerst een kopie van `C:\ProgramData\Crovus` (of gebruik de backup uit de handleiding, hoofdstuk 10) en
installeer de nieuwe MSI over de oude heen. Gegevens en `config.toml` blijven staan.
De volledige handleiding staat na installatie in `C:\Program Files\AmusedCrow\Crovus\docs\admin-guide.nl.md`.

### Install (English)

1. Download the MSI and check the checksum in PowerShell: `(Get-FileHash .\{{MSI}}).Hash` must exactly match the SHA-256 above.
   **If it differs, do not install.**
2. The MSI is not code-signed yet, so Windows may show "Windows protected your PC" (SmartScreen): choose **More info** > **Run anyway**,
   or unblock it first with `Unblock-File .\{{MSI}}`. Managed environments (AppLocker, WDAC, Intune) may block it without that option;
   ask your IT administrator to allow the MSI.
3. **Isolate first (open mode):** a fresh install starts without login, and anyone who can reach Crovus is an administrator until
   you turn login on. The installer opens ports 8443 and 80 on private and domain networks. So **before installing**, disconnect the
   server from the network or block inbound traffic on ports 8443 and 80 (IPv4 and IPv6) with a block rule, which takes
   precedence over the installer's allow rule. Only lift that after step 6. This also applies when upgrading an installation
   that still runs in open mode.
4. Run the MSI (administrator rights required). The **Crovus** service starts automatically.
5. On the server itself, open **Start > AmusedCrow > Crovus** or `https://localhost:8443`. The browser first warns about the
   self-signed certificate; replace it with your own certificate later (admin guide, chapter 4).
6. Go straight to **Settings > Users**: create an administrator with a password of at least 12 characters, turn on
   **Require login** and check in a new private browser window that you have to sign in. Only now lift the isolation from
   step 3; Crovus is then ready for use on the network.

**Updating:** first copy `C:\ProgramData\Crovus` (or use the backup from the admin guide, chapter 10), then install the new MSI
over the old one. Data and `config.toml` are kept.
Full guide after installation: `C:\Program Files\AmusedCrow\Crovus\docs\admin-guide.en.md`.

### Bekende beperkingen / Known limitations

- Niet ondertekend (SmartScreen-waarschuwing). / Not code-signed (SmartScreen warning).
- Alleen Windows x64 in deze release; macOS en Debian volgen. / Windows x64 only in this release; macOS and Debian follow.
- Gegevens van Uitgifte RS of GearTrack worden niet overgenomen. / Data from Uitgifte RS or GearTrack is not migrated.

Licenties van meegeleverde opensourcecomponenten staan na installatie in `C:\Program Files\AmusedCrow\Crovus\licenses`.
/ Licences of bundled open-source components are installed in `C:\Program Files\AmusedCrow\Crovus\licenses`.

### Getest / Tested

De MSI in deze release is in GitHub Actions op een schone Windows-machine geinstalleerd, gerepareerd en verwijderd. Bestaat er
in deze repository een eerdere release, dan is ook de upgrade vanaf die release getest. De testrapporten staan als bijlage bij
deze release (test-report-vers.json, en bij een upgradetest test-report-upgrade.json).

The MSI in this release was installed, repaired and uninstalled on a clean Windows machine in GitHub Actions. If this repository
has an earlier release, the upgrade from that release was tested too. The test reports are attached to this release.
