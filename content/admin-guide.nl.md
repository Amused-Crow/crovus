# Crovus — beheerdershandleiding

Versie 1.0. Voor de beheerder die Crovus installeert en inricht. Vragen: AmusedCrow support, info@amusedcrow.com.

Crovus heette eerder GearTrack. Een bestaande GearTrack-installatie wordt bij het installeren van Crovus vervangen; de oude gegevens blijven staan in de oude map (`C:\ProgramData\GearTrack` of `C:\ProgramData\UitgifteRS`, `/var/lib/geartrack` of `/Library/Application Support/GearTrack`). Wil je ze houden, kopieer ze dan volgens hoofdstuk 10.2 naar de Crovus-map.

## 1. Wat Crovus is

Crovus registreert welke apparatuur je aan welke medewerker uitgeeft en weer inneemt. De medewerker tekent een overeenkomst; die komt als PDF op jullie briefpapier.

- Eén programma dat als service draait, met de database (SQLite) erin. Geen aparte databaseserver.
- Eén installatie per locatie. Werkt zonder internet; alleen de medewerkersync heeft verbinding nodig.
- Bediening via de browser: pc, tablet of telefoon.
- Rollen: **beheerder**, **uitgever** en **alleen-lezen**.

## 2. Voorbereiding

| Wat | Toelichting |
|---|---|
| Server | Windows Server (getest op 2022), Debian 12 of nieuwer (amd64) of macOS op Apple Silicon. Schijfruimte groeit met het aantal PDF's; houd een paar GB vrij. |
| Poort | Standaard 8443 (HTTPS). Zet hem open in de firewall voor de pc's en tablets van de uitgevers. |
| Certificaat | Een certificaat van jullie eigen CA of een publieke CA, zodat browsers niet waarschuwen. Zonder certificaat maakt Crovus er zelf een (browser waarschuwt). |
| Directory | Active Directory via LDAPS (poort 636), óf Microsoft Entra ID (uitgaand HTTPS naar Microsoft). Kies één bron. |
| Backup | Een netwerkshare of map waar het serviceaccount mag schrijven. |
| Printer | Lokaal op de server geïnstalleerd en getest vanuit het besturingssysteem. |

## 3. Installeren

De installers zijn (nog) niet digitaal ondertekend. Je besturingssysteem waarschuwt daarom eenmalig. Controleer de SHA-256 van het bestand met de waarde die je van AmusedCrow kreeg.

### 3.1 Windows Server

1. Rechtsklik op `Crovus-<versie>-windows-x64.msi` > **Eigenschappen** > vink **Blokkering opheffen** aan als die optie er staat.
2. Dubbelklik de MSI. Ziet je "Windows heeft uw pc beveiligd" (SmartScreen): **Meer informatie** > **Toch uitvoeren**.
3. Volg de wizard. Crovus komt in `C:\Program Files\AmusedCrow\Crovus`, de gegevens in `C:\ProgramData\Crovus`.
4. De service **Crovus** start automatisch, ook na een herstart. De installer zet een firewallregel "Crovus" voor poort 8443 en 80 (profielen privé en domein). Kies je een andere poort, pas dan de regel aan.
5. Open **Start > AmusedCrow > Crovus** of `https://localhost:8443`.

### 3.2 Debian

```
sudo apt install ./crovus_<versie>_amd64.deb
```

- Installeert ook `qpdf` en `cups-client` uit je Debian-bron (de server heeft dus een apt-bron of mirror nodig).
- Service: `systemctl status crovus`. Config: `/etc/crovus/config.toml`. Gegevens: `/var/lib/crovus`.
- Is poort 8443 bezet? Zet een vrije poort in `[server] listen` en `sudo systemctl restart crovus`.

### 3.3 macOS (Apple Silicon)

1. Dubbelklik `Crovus-<versie>-macos-arm64.pkg`. Blokkeert macOS het pakket: open **Systeeminstellingen > Privacy en beveiliging** en klik **Open toch**.
2. Volg de installer. De service draait als LaunchDaemon; gegevens staan in `/Library/Application Support/Crovus`, logs in `/Library/Logs/Crovus`.
3. Open **Programma's > AmusedCrow > Crovus**.

Een Intel-Mac wordt in versie 1.0 niet ondersteund.

### 3.4 Eerste start

1. Na installatie staat **login uit** (open modus): iedereen die de pagina opent is beheerder. Een rode balk waarschuwt hiervoor.
2. Vul bij **Instellingen > Algemeen** de bedrijfsnaam, locatie en standaardtaal in. Zonder bedrijfsnaam komen er lege plekken in de PDF's.
3. Maak bij **Instellingen > Gebruikers** een lokale beheerder met een wachtwoord van minstens 12 tekens.
4. Zet daarna **Login verplicht** aan. **In productie moet login altijd aan staan.** Daarna log je in met de beheerder.

Noodaccount via de commandoregel (wachtwoord via invoer, komt niet in de geschiedenis):

- Windows (als beheerder): `"C:\Program Files\AmusedCrow\Crovus\crovus.exe" create-admin beheer --config C:\ProgramData\Crovus\config.toml`, typ het wachtwoord en Enter.
- Debian: zie `/usr/share/doc/crovus/README.Debian`.

## 4. HTTPS-certificaat

1. Zet het certificaat (met tussencertificaten) en de sleutel als PEM-bestanden op de server, bijvoorbeeld in `<datamap>\tls\`.
2. Vul in `config.toml` onder `[server]` in: `tls_cert = "...cert.pem"` en `tls_key = "...key.pem"`.
3. Herstart de service (Windows: `Restart-Service Crovus`; Debian: `systemctl restart crovus`; macOS: `sudo launchctl kickstart -k system/com.amusedcrow.crovus`).
4. Vernieuw het certificaat vóór de vervaldatum en herstart opnieuw.

Wil je dat `http://` doorstuurt naar `https://`, zet dan `http_redirect_port = 80`.

## 5. Gebruikers en rollen

| Rol | Mag |
|---|---|
| Beheerder | Alles, inclusief instellingen, gebruikers en import |
| Uitgever | Uitgeven, innemen, assets beheren, labels |
| Alleen-lezen | Bekijken en exporteren |

- **Lokaal account:** gebruikersnaam en wachtwoord in Crovus. Houd altijd één lokale beheerder als noodaccount.
- **AD-account (LDAP):** maak bij Instellingen > Gebruikers een gebruiker met type **LDAP** en dezelfde gebruikersnaam als in AD, en kies de rol. Het wachtwoord controleert AD. Crovus leest geen AD-groepen: de rol stel je per gebruiker in.
- Na 5 foute pogingen wordt inloggen voor dat account 15 minuten geblokkeerd.

## 6. Medewerkers koppelen

Kies bij **Instellingen > Synchronisatie** één bron. Medewerkers worden alleen gelezen en lokaal bewaard: uitgeven werkt ook als de directory even weg is.

### 6.1 Active Directory (LDAPS)

| Veld | Voorbeeld |
|---|---|
| Server-URL | `ldaps://dc01.bedrijf.local:636` |
| Bind-account | een account met alleen leesrechten, bv. `CN=svc-crovus,OU=Service,DC=bedrijf,DC=local` |
| Bind-wachtwoord | wordt versleuteld opgeslagen |
| Zoekbasis | de OU met medewerkers, bv. `OU=Medewerkers,DC=bedrijf,DC=local` |
| Filter | standaard alle personen; pas aan om bv. alleen één OU of groep te nemen |
| Inlogformaat | `{username}` of `BEDRIJF\{username}` of `{username}@bedrijf.local` |

- Het servercertificaat moet vertrouwd zijn door de server waarop Crovus draait (jullie interne CA in het certificaatarchief van het besturingssysteem). "Servercertificaat niet controleren" is alleen voor testen.
- Klik **Opslaan en verbinding testen**, daarna **Nu synchroniseren**.

### 6.2 Microsoft Entra ID

1. Entra admin center > **App-registraties** > **Nieuwe registratie** (naam "Crovus", één tenant).
2. **API-machtigingen** > Microsoft Graph > **Toepassingsmachtigingen** > `User.Read.All`. Let op: niet **Gedelegeerde machtigingen**. Die zijn voor SSO-aanmelding; de synchronisatie draait zonder gebruiker en heeft de toepassingsmachtiging nodig.
3. **Beheerderstoestemming verlenen** (hiervoor is een globale beheerder of een toepassingsbeheerder nodig; regel dit vroeg).
4. **Certificaten en geheimen** > nieuw clientgeheim. Noteer de vervaldatum.
5. Vul Tenant-ID, Client-ID en het geheim in Crovus in, test en synchroniseer.

Vernieuw het geheim vóór de vervaldatum, anders stopt de sync (uitgeven blijft werken).

### 6.3 Gedrag

- Uitgeschakelde of verdwenen accounts komen bij **Uit dienst**. Wie nog spullen heeft, zie je daar meteen.
- Mislukt de sync, dan meldt Crovus dat aan beheerders en werkt verder met de laatste gegevens.

## 7. Assets, import en labels

- Standaardtypes zijn er al; eigen types met eigen velden maak je bij **Instellingen > Assettypes**.
- **Import** (Instellingen > Import): upload een Excel- of CSV-bestand, koppel de kolommen, bekijk het foutrapport en bevestig. Je kunt opnieuw importeren na het verbeteren van het bestand.
- **Labels:** bij Labels ken je tags toe aan assets zonder tag en print je A4-etiketvellen of op een labelprinter (instellingen bij Instellingen > Labels).
- Scanners werken als toetsenbord: zet de cursor in het scanveld en scan.

## 8. Overeenkomsten, briefpapier en printen

- **Overeenkomsten** (Instellingen > Overeenkomsten): de meegeleverde teksten zijn concepten; laat ze juridisch toetsen voordat je ze gebruikt. Eigen teksten per taal kun je toevoegen. Elke PDF bewaart de tekst van dat moment.
- **Briefpapier** (Instellingen > Briefpapier): upload een PDF voor pagina 1 en een voor pagina 2 en verder (A4, één pagina, niet beveiligd). Laat ruimte in het midden. Bekijk het resultaat met **Voorbeeld**.
- **Printer** (Instellingen > Printer): kies een printer op de server of laat het veld leeg voor de standaardprinter. Bij een printerfout blijft de PDF bewaard.

## 9. Taal en bewaartermijn

- Standaardtaal van de installatie bij Instellingen > Algemeen; elke gebruiker kan zijn eigen taal kiezen. Beschikbaar: Engels, Nederlands, Duits.
- **Bewaartermijn** (Instellingen > Algemeen): na hoeveel dagen gegevens van medewerkers die uit dienst zijn en alles hebben ingeleverd verdwijnen, met hun uitgiftes, innames en PDF's; ook oudere auditregels. 0 = nooit. Stem dit af met jullie privacybeleid.
- Het **auditlog** toont elke wijziging met wie en wanneer.

## 10. Backup en terugzetten

### 10.1 Backup

Zet in `config.toml`:

```
[backup]
target_dir = "\\\\nas\\backup\\crovus"   # of /mnt/backup/crovus
time = "02:30"
keep = 14
```

Herstart de service. Elke nacht komt er een kopie van de database (`crovus-JJJJMMDD-uummss.db`) plus de mappen `documents` en `letterhead` in de doelmap. Mislukt een backup, dan zien beheerders een melding. Met `crovus backup-now --config <pad>` maak je er direct een.

**Bewaar `secret.key` apart.** Dit bestand in de datamap versleutelt het LDAP-wachtwoord en het Entra-geheim. Het zit bewust niet in de backup. Kopieer het eenmalig naar een veilige plek (bijvoorbeeld een wachtwoordkluis of een versleutelde USB).

### 10.2 Terugzetten

1. Installeer Crovus (dezelfde versie) op de server, of stop de service op de bestaande server.
2. Stop de service.
3. Zet in de datamap terug: de laatste `crovus-*.db` als `crovus.db` (verwijder eventuele `crovus.db-wal` en `crovus.db-shm`), en de mappen `documents` en `letterhead`.
4. Zet `secret.key` terug. Heb je die niet, dan vul je na het starten het LDAP-wachtwoord of Entra-geheim opnieuw in bij Instellingen > Synchronisatie.
5. Debian: `sudo chown -R crovus:crovus /var/lib/crovus`. macOS: `sudo chown -R _crovus "/Library/Application Support/Crovus"`.
6. Start de service en controleer: inloggen, **Nu synchroniseren**, een bestaand document openen en **Controleren** (SHA-256 klopt), en een testuitgifte.

Oefen het terugzetten regelmatig op een testmachine.

## 11. Bijwerken en terugdraaien

1. Maak vooraf een backup (`backup-now`) en controleer die.
2. Installeer de nieuwe versie over de oude heen (MSI, `apt install ./...deb` of de pkg). Gegevens en instellingen blijven staan; de database wordt automatisch bijgewerkt.
3. Controleer: inloggen, een uitgifte, PDF en printer.

**Terugdraaien:** service stoppen, de vorige versie installeren, de backup van vóór de update terugzetten (hoofdstuk 10.2). Een bijgewerkte database werkt niet altijd met een oudere versie; zet daarom altijd de oude backup terug.

## 12. Beveiliging

- Login aan in productie, met persoonlijke accounts. Deel geen accounts.
- Eigen certificaat (hoofdstuk 4). Houd het besturingssysteem bijgewerkt.
- Alleen de service en beheerders hebben rechten op de datamap.
- Wachtwoorden worden gehasht opgeslagen; het LDAP-wachtwoord en Entra-geheim versleuteld met `secret.key`.

## 13. Problemen oplossen

| Probleem | Oplossing |
|---|---|
| Pagina opent niet | Draait de service? Is de poort vrij en open in de firewall? Zie de logs. |
| Browser waarschuwt voor het certificaat | Installeer een eigen certificaat (hoofdstuk 4). |
| Sync mislukt | Testverbinding bij Instellingen > Synchronisatie. Vaak: certificaat niet vertrouwd, firewall, verlopen Entra-geheim. |
| PDF zonder briefpapier | Briefpapier opnieuw uploaden; controleer dat het een gewone, niet-beveiligde A4-PDF is. |
| Printer doet niets | Test de printer vanuit het besturingssysteem. De PDF blijft bewaard en is te downloaden. |
| Traag bij piek | Sluit de datamap uit van de virusscanner; controleer schijfruimte. |

**Logs:** Windows `C:\ProgramData\Crovus\logs`; Debian `/var/lib/crovus/logs` en `journalctl -u crovus`; macOS `/Library/Logs/Crovus` en `/Library/Application Support/Crovus/logs`.

Bij een supportvraag: versie (onderaan de inlogpagina), tijdstip en het logbestand van die dag. Stuur geen persoonsgegevens mee.
