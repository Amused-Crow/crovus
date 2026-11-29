# i18n-glossary — Crovus

Vaste terminologie voor UI, PDF's en documentatie. Gebruik deze termen overal hetzelfde. Standaardtaal is Engels; NL en DE zijn de eerste extra talen. Sleutels (`key`) zijn voorstellen voor de vertaalbestanden.

Regels:
- Spreek de medewerker in PDF's aan met "je" (NL), "you" (EN) en "Sie" (DE). In de UI voor uitgevers: "je" / "you" / "Sie".
- Duits: genderneutraal waar het kan zonder omslachtig te worden ("Mitarbeiter/in" in formele teksten, "Mitarbeitende" in korte UI-labels). Kies één variant per scherm.
- Gebruik geen "asset" in teksten voor medewerkers: in PDF's is het "item" / "item" / "Gegenstand". In de UI voor uitgevers is "asset" toegestaan.
- Namen van knoppen: werkwoord eerst (Uitgeven, Innemen, Opslaan).

## Kernbegrippen

| key | EN | NL | DE | Opmerking |
|---|---|---|---|---|
| asset | asset | asset | Asset | Alleen UI voor uitgevers/beheerders |
| item | item | item | Gegenstand | In PDF's en in teksten voor medewerkers |
| asset_type | asset type | assettype | Asset-Typ | |
| custom_field | custom field | eigen veld | eigenes Feld | |
| issue (noun) | issue | uitgifte | Ausgabe | |
| issue (verb) | issue | uitgeven | ausgeben | Knop: "Uitgeven" / "Issue" / "Ausgeben" |
| return (noun) | return | inname | Rücknahme | Vanuit de uitgever gezien |
| return (verb) | return | innemen | zurücknehmen | Knop: "Innemen" / "Return" / "Zurücknehmen" |
| hand in | return | inleveren | zurückgeben | Vanuit de medewerker gezien, in PDF's |
| employee | employee | medewerker | Mitarbeiter/in | |
| employee_id | employee ID | personeelsnummer | Personalnummer | |
| department | department | afdeling | Abteilung | |
| employer / company | employer | werkgever | Arbeitgeber | In PDF's; in UI "organisatie" / "organisation" / "Organisation" |
| location | location | locatie | Standort | |
| agreement | agreement | overeenkomst | Vereinbarung | Volledige titel in PDF's: zie hieronder |
| issue_agreement | issue agreement | uitgifteovereenkomst | Überlassungsvereinbarung | Titel PDF: "Equipment Issue Agreement" / "Uitgifteovereenkomst bedrijfsmiddelen" / "Überlassungsvereinbarung für Arbeitsmittel" |
| return_receipt | return receipt | innamebewijs | Rückgabebeleg | |
| agreement_template | agreement text | overeenkomsttekst | Vereinbarungstext | Standaard of eigen tekst per taal |
| issuer (person) | issuer | uitgever | Ausgeber/in | Persoon die uitgeeft; ook rolnaam |
| signature | signature | handtekening | Unterschrift | |
| sign | sign | tekenen | unterschreiben | Op scherm |
| signed_on_screen | signed on screen | digitaal getekend | digital unterschrieben | Status |
| signed_on_paper | signed on paper | op papier getekend | auf Papier unterschrieben | Status |
| upload_scan | upload scan | scan uploaden | Scan hochladen | Optioneel |
| scan (barcode) | scan | scannen | scannen | Barcode/QR/serienummer invoeren met scanner |
| asset_tag | asset tag | assettag | Asset-Tag | |
| serial_number | serial number | serienummer | Seriennummer | |
| imei | IMEI | IMEI | IMEI | Blijft IMEI |
| brand_model | brand / model | merk / model | Marke / Modell | |
| purchase_date | purchase date | aankoopdatum | Anschaffungsdatum | |
| notes | notes | notities | Notizen | |
| history | history | historie | Verlauf | Per asset en per medewerker |
| audit_log | audit log | auditlog | Prüfprotokoll | Alternatief "Änderungsprotokoll" niet gebruiken |
| overview | overview | overzicht | Übersicht | |
| export | export | exporteren | exportieren | CSV / Excel |
| import | import | importeren | importieren | Eenmalig vanuit Excel/CSV |
| sync | sync | synchronisatie | Synchronisierung | Werkwoord: synchroniseren / synchronize / synchronisieren |
| last_sync | last sync | laatste synchronisatie | Letzte Synchronisierung | |
| offline_notice | No connection. Issuing and returning still work. | Geen verbinding. Uitgeven en innemen werken gewoon door. | Keine Verbindung. Ausgabe und Rücknahme funktionieren weiterhin. | Standaardmelding bij sync-fout |
| letterhead | letterhead | briefpapier | Briefpapier | Eerste pagina van de PDF |
| continuation_paper | continuation paper | vervolgpapier | Folgeseitenpapier | Pagina 2 en verder. EN alternatief "continuation sheet" niet gebruiken |
| preview | preview | voorbeeld | Vorschau | |
| print | print | printen | drucken | |
| printer | printer | printer | Drucker | |
| download_pdf | download PDF | PDF downloaden | PDF herunterladen | |
| label (barcode) | label | label | Etikett | Module na v1 |
| language | language | taal | Sprache | |
| item_count | {n} item(s) | {n} item(s) | {n} Gegenstand/Gegenstände | Gebruik plural-regels van Fluent |

## Conditie-opties (bij inname en uitgifte)

| key | EN | NL | DE |
|---|---|---|---|
| condition | condition | conditie | Zustand |
| condition_good | Good | Goed | In Ordnung |
| condition_damaged | Damaged | Beschadigd | Beschädigt |
| condition_defective | Defective | Defect | Defekt |
| condition_missing | Missing | Ontbrekend | Fehlt |
| condition_note | Note | Toelichting | Anmerkung |

## Assetstatussen

| key | EN | NL | DE |
|---|---|---|---|
| status | status | status | Status |
| status_available | Available | Beschikbaar | Verfügbar |
| status_issued | Issued | Uitgegeven | Ausgegeben |
| status_defective | Defective | Defect | Defekt |
| status_retired | Retired | Afgevoerd | Ausgemustert |

## Ondertekeningsstatus van een uitgifte

| key | EN | NL | DE |
|---|---|---|---|
| sign_pending | Awaiting signature | Wacht op handtekening | Unterschrift ausstehend |
| sign_screen | Signed on screen | Digitaal getekend | Digital unterschrieben |
| sign_paper | Signed on paper | Op papier getekend | Auf Papier unterschrieben |
| sign_paper_scan | Signed on paper (scan attached) | Op papier getekend (scan toegevoegd) | Auf Papier unterschrieben (Scan angehängt) |

## Medewerkerstatus

| key | EN | NL | DE |
|---|---|---|---|
| employee_active | Active | Actief | Aktiv |
| employee_left | Left the company | Uit dienst | Ausgeschieden |
| employee_left_with_items | Left, still has items | Uit dienst, nog items | Ausgeschieden, noch Gegenstände |
| employee_source | Source | Bron | Quelle |
| source_ad | Active Directory | Active Directory | Active Directory |
| source_entra | Microsoft Entra ID | Microsoft Entra ID | Microsoft Entra ID |
| source_local | Local | Lokaal | Lokal |

## Rollen

| key | EN | NL | DE |
|---|---|---|---|
| role | role | rol | Rolle |
| role_admin | Administrator | Beheerder | Administrator/in |
| role_issuer | Issuer | Uitgever | Ausgeber/in |
| role_readonly | Read-only | Alleen-lezen | Nur Lesen |
| emergency_account | Emergency account | Noodaccount | Notfallkonto |

Opmerking: in de productbeschrijving heten de rollen "beheerder / uitgever / alleen-lezen". Gebruik die termen. In de UI geen "admin" in het Nederlands.

## Acties en knoppen

| key | EN | NL | DE |
|---|---|---|---|
| save | Save | Opslaan | Speichern |
| cancel | Cancel | Annuleren | Abbrechen |
| delete | Delete | Verwijderen | Löschen |
| edit | Edit | Bewerken | Bearbeiten |
| search | Search | Zoeken | Suchen |
| add | Add | Toevoegen | Hinzufügen |
| remove | Remove | Verwijderen uit lijst | Aus Liste entfernen |
| next | Next | Volgende | Weiter |
| back | Back | Terug | Zurück |
| confirm | Confirm | Bevestigen | Bestätigen |
| clear_signature | Clear signature | Handtekening wissen | Unterschrift löschen |
| sign_here | Sign here | Teken hier | Hier unterschreiben |
| finish_issue | Finish and issue | Afronden en uitgeven | Abschließen und ausgeben |
| select_employee | Select employee | Medewerker kiezen | Mitarbeiter/in auswählen |
| add_item | Add item | Item toevoegen | Gegenstand hinzufügen |
| choose_agreement | Choose agreement text | Overeenkomsttekst kiezen | Vereinbarungstext wählen |
| mark_defective | Mark as defective | Markeren als defect | Als defekt markieren |
| retire | Retire | Afvoeren | Ausmustern |
| backup | Backup | Back-up | Datensicherung |
| restore | Restore | Terugzetten | Wiederherstellen |
| settings | Settings | Instellingen | Einstellungen |
| users | Users | Gebruikers | Benutzer |

## Foutmeldingen (vaste teksten)

| key | EN | NL | DE |
|---|---|---|---|
| err_already_issued | This item is already issued to {name}. Return it first. | Dit item is al uitgegeven aan {name}. Neem het eerst in. | Dieser Gegenstand ist bereits an {name} ausgegeben. Bitte zuerst zurücknehmen. |
| err_not_found | No item found for "{code}". | Geen item gevonden voor "{code}". | Kein Gegenstand für „{code}" gefunden. |
| err_not_available | This item has status "{status}" and cannot be issued. | Dit item heeft status "{status}" en kan niet worden uitgegeven. | Dieser Gegenstand hat den Status „{status}" und kann nicht ausgegeben werden. |
| err_signature_missing | A signature is required. | Een handtekening is verplicht. | Eine Unterschrift ist erforderlich. |
| err_sync_failed | Synchronisation failed. Working with the last known data from {datetime}. | Synchronisatie mislukt. Je werkt met de laatst bekende gegevens van {datetime}. | Synchronisierung fehlgeschlagen. Es wird mit den zuletzt bekannten Daten vom {datetime} gearbeitet. |
| err_printer | The printer could not be reached. The PDF is saved; try again or download it. | De printer is niet bereikbaar. De PDF is opgeslagen; probeer opnieuw of download hem. | Der Drucker ist nicht erreichbar. Die PDF ist gespeichert; bitte erneut versuchen oder herunterladen. |
| err_no_permission | You do not have permission for this. | Je hebt hier geen rechten voor. | Dafür fehlt Ihnen die Berechtigung. |

## Datum en getallen

- EN: 22 Nov 2026 (dd MMM yyyy) en 24-uurs tijd; NL: 22-11-2026; DE: 22.11.2026.
- Datum opslaan als ISO 8601; formatteren per taal in de weergave.
- Taal van de PDF volgt de taal die bij de uitgifte is gekozen (standaard: taal van de medewerker, anders van de installatie), niet de taal van de ingelogde gebruiker.
