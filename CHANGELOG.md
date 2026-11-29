# Changelog — Crovus (voorheen GearTrack)


## Ongepubliceerd

- **Nieuwe naam: Crovus** (voorheen GearTrack), overal: app, PDF, printtaak, installers, binary `crovus`, service, mappen, firewallregel, Debian-pakket `crovus`, launchd-label `com.amusedcrow.crovus`, env-vars `CROVUS_*`.
- AmusedCrow-logo in de kopbalk, zijbalk, inlogpagina en als favicon (licht en donker thema).
- Overstap van GearTrack: de MSI (zelfde UpgradeCode) vervangt GearTrack of Uitgifte RS en verwijdert hun oude firewallregels; het deb-pakket heeft `Conflicts/Replaces: geartrack`; de macOS-pkg stopt en verwijdert de oude LaunchDaemon en starter. Gegevens worden niet automatisch overgezet.
- Entra-sync: aparte melding als de app-registratie geen toepassingsmachtiging `User.Read.All` heeft (Graph 403).

## 1.0.0-rc.1 (2026-11-25)

- **Handleidingen:** beheerdershandleiding EN/NL en instructiekaart EN/NL/DE, meegeleverd in elk installatiepakket.
- **Packaging:** Debian-versie `1.0.0~rc.1` (upgrade naar 1.0.0 werkt), `qpdf (>= 10)` als afhankelijkheid; macOS-pkg weigert te bouwen zonder qpdf; MSI-versie numeriek (1.0.0).
- Eerder (0.1.0): uitgifte en inname met handtekening en PDF op briefpapier, AD/Entra-sync, import, labels met QR/Code128, open modus, installers voor Windows, Debian en macOS.
