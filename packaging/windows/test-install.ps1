# Installeert een Crovus-MSI en controleert de installatie. Voor CI (GitHub Actions) en handmatig gebruik.
#   powershell -ExecutionPolicy Bypass -File packaging\windows\test-install.ps1 -Msi <pad> [-UpgradeFrom <oudere msi>] [-Repair] [-Uninstall]
#   -UpgradeFrom  installeer eerst deze MSI, dan -Msi eroverheen (major upgrade), en controleer dat het oude product
#                 echt vervangen is en dat data en een gewijzigde config.toml blijven
#   -Repair       draai daarna msiexec /fa en controleer dat een gewijzigde config.toml niet wordt overschreven
#   -Uninstall    verwijder Crovus aan het eind en controleer dat service en firewallregel weg zijn
#   -LogDir       waar de msiexec-logs en test-report.json komen (standaard: dist\test)
# Exitcode 0 = alles groen; 1 = een of meer controles faalden (zie test-report.json, dat ook bij een vroege fout
# wordt geschreven). Werkt in Windows PowerShell 5.1 en PowerShell 7.
# Vereist beheerdersrechten. Installeert echt: niet draaien op een machine waar Crovus in gebruik is.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Msi,
    [string]$UpgradeFrom,
    [switch]$Repair,
    [switch]$Uninstall,
    [string]$LogDir = (Join-Path $PSScriptRoot 'dist\test')
)
$ErrorActionPreference = 'Stop'
New-Item -ItemType Directory -Force $LogDir | Out-Null
$results = [System.Collections.Generic.List[object]]::new()
$program = 'C:\Program Files\AmusedCrow\Crovus'
$data = 'C:\ProgramData\Crovus'
$config = Join-Path $data 'config.toml'
$uninstallKey = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall'

# Een controle: $test geeft $true/$false, of een tekst (= geslaagd met toelichting). Een uitzondering = gefaald.
# Met -Requires wordt de controle overgeslagen (als gefaald) wanneer een eerdere controle met die naam faalde.
function Check([string]$name, [scriptblock]$test, [string]$Requires) {
    if ($Requires -and -not ($results | Where-Object { $_.check -eq $Requires -and $_.ok })) {
        $results.Add([pscustomobject]@{ check = $name; ok = $false; detail = "overgeslagen: '$Requires' faalde" })
        Write-Host "SKIP $name" -ForegroundColor Yellow
        return
    }
    try { $r = & $test; $last = @($r)[-1]; $ok = if ($last -is [bool]) { $last } else { $null -ne $last }; $detail = if ($last -is [string]) { $last } else { '' } }
    catch { $ok = $false; $detail = "$_" }
    $results.Add([pscustomobject]@{ check = $name; ok = [bool]$ok; detail = $detail })
    Write-Host "$(if ($ok) { 'OK  ' } else { 'FOUT' }) $name $(if ($detail) { "- $detail" })" -ForegroundColor $(if ($ok) { 'Green' } else { 'Red' })
}
function Invoke-Msi([string[]]$msiArgs, [string]$log) {
    $p = Start-Process msiexec.exe -ArgumentList ($msiArgs + @('/qn', '/norestart', '/l*v', "`"$log`"")) -Wait -PassThru
    if ($p.ExitCode -eq 3010) { throw 'msiexec exit 3010: herstart vereist, de installatie is pas na een herstart compleet' }
    if ($p.ExitCode -ne 0) {
        $fail = Select-String -Path $log -Pattern 'Return value 3' -SimpleMatch -ErrorAction SilentlyContinue | Select-Object -First 3
        throw "msiexec exit $($p.ExitCode); $(($fail | ForEach-Object Line) -join ' | ')"
    }
    "exit 0"
}
function Get-MsiProperty([string]$path, [string]$name) {
    $installer = New-Object -ComObject WindowsInstaller.Installer
    $db = $installer.GetType().InvokeMember('OpenDatabase', 'InvokeMethod', $null, $installer, @($path, 0))
    $view = $db.GetType().InvokeMember('OpenView', 'InvokeMethod', $null, $db, @("SELECT Value FROM Property WHERE Property='$name'"))
    [void]$view.GetType().InvokeMember('Execute', 'InvokeMethod', $null, $view, $null)
    $rec = $view.GetType().InvokeMember('Fetch', 'InvokeMethod', $null, $view, $null)
    $value = if ($rec) { [string]$rec.GetType().InvokeMember('StringData', 'GetProperty', $null, $rec, [object[]]@(1)) }
    [void]$view.GetType().InvokeMember('Close', 'InvokeMethod', $null, $view, $null)
    [void][Runtime.InteropServices.Marshal]::ReleaseComObject($db)
    return $value.Trim()
}
# Aantal geregistreerde producten met deze naam. Altijd via @(...).Count: in 5.1 geeft .Count op een enkel
# PSCustomObject $null.
function Get-RegisteredCount([string]$name) { @(Get-ItemProperty "$uninstallKey\*" -ErrorAction SilentlyContinue | Where-Object DisplayName -eq $name).Count }
function Get-HttpCode([string]$url) {
    $code = & curl.exe -k -s -o NUL --connect-timeout 5 --max-time 15 -w '%{http_code}' $url
    if ($LASTEXITCODE -ne 0) { return "curl-$LASTEXITCODE" }
    $code
}
# Gereed = service draait, crovus.exe luistert op 8443 en /login antwoordt 200 of 303; begrensd op $seconds.
function Wait-Ready([int]$seconds = 90) {
    $deadline = (Get-Date).AddSeconds($seconds); $state = ''
    do {
        $svc = Get-Service Crovus -ErrorAction SilentlyContinue
        $listen = Get-NetTCPConnection -State Listen -LocalPort 8443 -ErrorAction SilentlyContinue | Select-Object -First 1
        $owner = if ($listen) { (Get-Process -Id $listen.OwningProcess -ErrorAction SilentlyContinue).Path } else { '' }
        $code = if ($listen) { Get-HttpCode 'https://localhost:8443/login' } else { '' }
        $state = "service=$($svc.Status) listener=$owner http=$code"
        if ($svc.Status -eq 'Running' -and $owner -eq "$program\crovus.exe" -and $code -in '200', '303') { return "HTTP $code" }
        Start-Sleep -Seconds 2
    } while ((Get-Date) -lt $deadline)
    throw "niet gereed na $seconds s ($state)"
}
function Add-ConfigMarker([string]$tag) {
    $m = "# test-install marker $tag $([guid]::NewGuid())"
    # Geldige TOML-commentaarregel; zonder BOM toevoegen (Add-Content in 5.1 kan een BOM midden in het bestand zetten).
    [IO.File]::AppendAllText($config, "`r`n$m`r`n", (New-Object Text.UTF8Encoding $false))
    $m
}
function Test-ConfigMarker([string]$marker) {
    if (-not $marker) { throw 'geen marker gezet' }
    Select-String -Path $config -Pattern $marker -SimpleMatch -Quiet
}

$newCode = $null; $newVersion = $null; $failed = @()
try {
    $Msi = (Resolve-Path $Msi).Path
    if ($UpgradeFrom) { $UpgradeFrom = (Resolve-Path $UpgradeFrom).Path }
    $newCode = Get-MsiProperty $Msi 'ProductCode'
    $newVersion = Get-MsiProperty $Msi 'ProductVersion'
    if (-not $newCode -or -not $newVersion) { throw "ProductCode/ProductVersion niet leesbaar uit $Msi" }
    if ($UpgradeFrom) {
        $oldCode = Get-MsiProperty $UpgradeFrom 'ProductCode'
        Check 'Upgrade: oude en nieuwe MSI hebben een andere ProductCode' { if ($oldCode -eq $newCode) { throw "beide $newCode" }; "$oldCode -> $newCode" }
        Check 'Oude versie installeert' { Invoke-Msi @('/i', "`"$UpgradeFrom`"") "$LogDir\install-old.log" }
        Check 'Oude versie geregistreerd' { if (-not (Test-Path "$uninstallKey\$oldCode")) { throw "$oldCode niet geregistreerd" }; $true } -Requires 'Oude versie installeert'
        Check 'Oude versie gereed' { Wait-Ready } -Requires 'Oude versie installeert'
        Check 'Upgrade: data en config gemarkeerd' {
            New-Item -ItemType Directory -Force "$data\documents" | Out-Null
            Set-Content -Path "$data\documents\test-install-marker.txt" -Value 'blijft staan bij upgrade'
            $script:upgradeMarker = Add-ConfigMarker 'upgrade'
            $true
        } -Requires 'Oude versie installeert'
    }

    Check 'MSI installeert' { Invoke-Msi @('/i', "`"$Msi`"") "$LogDir\install.log" }
    Check 'Nieuwe ProductCode geregistreerd, met juiste versie' {
        $reg = Get-ItemProperty "$uninstallKey\$newCode" -ErrorAction Stop
        if ($reg.DisplayVersion -ne $newVersion) { throw "versie $($reg.DisplayVersion), verwacht $newVersion" }
        "$newCode $newVersion"
    } -Requires 'MSI installeert'
    Check 'Precies een Crovus-product geregistreerd' { $n = Get-RegisteredCount 'Crovus'; if ($n -ne 1) { throw "$n gevonden" }; $true }
    if ($UpgradeFrom) { Check 'Upgrade: oude ProductCode verdwenen' { -not (Test-Path "$uninstallKey\$oldCode") } -Requires 'Oude versie installeert' }
    Check 'Geen Uitgifte RS / GearTrack meer' { ((Get-RegisteredCount 'Uitgifte RS') + (Get-RegisteredCount 'GearTrack')) -eq 0 }
    Check 'Crovus gereed (service, listener, /login)' { Wait-Ready } -Requires 'MSI installeert'
    Check 'Service Crovus automatisch, als NT SERVICE\Crovus' {
        $s = Get-CimInstance Win32_Service -Filter "Name='Crovus'"
        if (-not $s) { throw 'service ontbreekt' }
        if ($s.StartMode -ne 'Auto' -or $s.StartName -ne 'NT SERVICE\Crovus') { throw "$($s.StartMode) / $($s.StartName)" }
        $true
    }
    Check 'Oude services weg' { -not (Get-Service UitgifteRS, GearTrack -ErrorAction SilentlyContinue) }
    Check 'Firewallregel Crovus: inkomend, toestaan, TCP 80+8443, Domain+Private' {
        $r = @(Get-NetFirewallRule -DisplayName 'Crovus' -ErrorAction Stop)
        if ($r.Count -ne 1) { throw "$($r.Count) regels met deze naam" }
        $pf = $r[0] | Get-NetFirewallPortFilter
        $profiles = ("$($r[0].Profile)" -split ',\s*' | Sort-Object) -join ','
        $ports = ($pf.LocalPort | Sort-Object) -join ','
        if ("$($r[0].Enabled)" -ne 'True' -or "$($r[0].Direction)" -ne 'Inbound' -or "$($r[0].Action)" -ne 'Allow' -or $pf.Protocol -ne 'TCP' -or $ports -ne '80,8443' -or $profiles -ne 'Domain,Private') {
            throw "enabled=$($r[0].Enabled) richting=$($r[0].Direction) actie=$($r[0].Action) $($pf.Protocol) $ports profiel=$profiles"
        }
        $true
    }
    Check 'Oude firewallregels weg' { -not (Get-NetFirewallRule -DisplayName 'Uitgifte RS', 'GearTrack' -ErrorAction SilentlyContinue) }
    Check 'Programmabestanden' {
        $need = 'crovus.exe', 'crovus.ico', 'pdfium.dll', 'vcruntime140.dll', 'third-party\qpdf\bin\qpdf.exe',
                'licenses\Crovus-LICENSE.txt', 'licenses\PDFium-LICENSE.txt', 'licenses\qpdf-LICENSE.txt', 'licenses\THIRD-PARTY-NOTICES.txt'
        $missing = $need | Where-Object { -not (Test-Path (Join-Path $program $_)) }
        if ($missing) { throw "ontbreekt: $($missing -join ', ')" }
        $docs = @(Get-ChildItem "$program\docs" -Filter *.md -ErrorAction Stop).Count
        if ($docs -lt 5) { throw "docs bevat $docs .md-bestanden, verwacht 5" }
        $true
    }
    Check 'config.toml aanwezig' { Test-Path $config }
    Check 'Datamap: alleen SYSTEM (F), Administrators (F), NT SERVICE\Crovus (M), niet overgenomen' {
        $acl = Get-Acl $data
        if (-not $acl.AreAccessRulesProtected) { throw 'erft rechten van de bovenliggende map' }
        $svcSid = (New-Object Security.Principal.NTAccount 'NT SERVICE\Crovus').Translate([Security.Principal.SecurityIdentifier]).Value
        $want = @{ 'S-1-5-18' = 'FullControl'; 'S-1-5-32-544' = 'FullControl'; $svcSid = 'Modify' }
        # Rechten per SID optellen, alleen ACE's die op de map zelf gelden (niet InheritOnly).
        $got = @{}
        foreach ($ace in $acl.Access) {
            if ("$($ace.AccessControlType)" -ne 'Allow') { throw "weigerregel voor $($ace.IdentityReference)" }
            $sid = $ace.IdentityReference.Translate([Security.Principal.SecurityIdentifier]).Value
            if (-not $got.ContainsKey($sid)) { $got[$sid] = [Security.AccessControl.FileSystemRights]0 }
            if (-not ($ace.PropagationFlags -band [Security.AccessControl.PropagationFlags]::InheritOnly)) { $got[$sid] = $got[$sid] -bor $ace.FileSystemRights }
        }
        $extra = $got.Keys | Where-Object { -not $want.ContainsKey($_) }
        if ($extra) { throw "extra rechten: $($extra -join ', ')" }
        foreach ($sid in $want.Keys) {
            if (-not $got.ContainsKey($sid)) { throw "ontbreekt: $sid" }
            if (($got[$sid] -band [Security.AccessControl.FileSystemRights]$want[$sid]) -ne [Security.AccessControl.FileSystemRights]$want[$sid]) { throw "$sid heeft $($got[$sid]), verwacht $($want[$sid])" }
        }
        $true
    }
    Check 'Startmenu AmusedCrow > Crovus' {
        $lnk = Get-ChildItem "$env:ProgramData\Microsoft\Windows\Start Menu\Programs\AmusedCrow" -Filter 'Crovus.*' -ErrorAction Stop | Select-Object -First 1
        (Get-Content $lnk.FullName -Raw) -match 'URL=https://localhost:8443/'
    }
    Check 'Poort 8443 door crovus.exe' {
        $c = Get-NetTCPConnection -State Listen -LocalPort 8443 -ErrorAction Stop | Select-Object -First 1
        $path = (Get-Process -Id $c.OwningProcess).Path
        if ($path -ne "$program\crovus.exe") { throw "luisteraar is $path" }
        $true
    } -Requires 'Crovus gereed (service, listener, /login)'
    Check 'Pagina noemt Crovus' {
        $html = & curl.exe -k -s -L --connect-timeout 5 --max-time 15 https://localhost:8443/
        if ($LASTEXITCODE -ne 0) { throw "curl exit $LASTEXITCODE" }
        ($html -join ' ') -match 'Crovus'
    } -Requires 'Crovus gereed (service, listener, /login)'

    if ($UpgradeFrom) {
        Check 'Upgrade: data blijft staan' { Test-Path "$data\documents\test-install-marker.txt" } -Requires 'Upgrade: data en config gemarkeerd'
        Check 'Upgrade: gewijzigde config.toml blijft staan' { Test-ConfigMarker $script:upgradeMarker } -Requires 'Upgrade: data en config gemarkeerd'
    }
    if ($Repair) {
        Check 'Reparatie: config gemarkeerd' { $script:repairMarker = Add-ConfigMarker 'repair'; $true } -Requires 'config.toml aanwezig'
        Check 'Reparatie (msiexec /fa)' { Invoke-Msi @('/fa', "`"$Msi`"") "$LogDir\repair.log" } -Requires 'MSI installeert'
        Check 'Na reparatie: Crovus gereed' { Wait-Ready } -Requires 'Reparatie (msiexec /fa)'
        Check 'Na reparatie: gewijzigde config.toml niet overschreven' { Test-ConfigMarker $script:repairMarker } -Requires 'Reparatie (msiexec /fa)'
    }
    if ($Uninstall) {
        Check 'Verwijderen' { Invoke-Msi @('/x', "`"$Msi`"") "$LogDir\uninstall.log" } -Requires 'MSI installeert'
        Check 'Na verwijderen: product weg' { -not (Test-Path "$uninstallKey\$newCode") } -Requires 'Verwijderen'
        Check 'Na verwijderen: service weg' { -not (Get-Service Crovus -ErrorAction SilentlyContinue) } -Requires 'Verwijderen'
        Check 'Na verwijderen: firewallregel weg' { -not (Get-NetFirewallRule -DisplayName 'Crovus' -ErrorAction SilentlyContinue) } -Requires 'Verwijderen'
        Check 'Na verwijderen: data blijft staan (Permanent)' { Test-Path $config } -Requires 'Verwijderen'
    }
}
catch {
    $results.Add([pscustomobject]@{ check = 'Onverwachte fout in het testscript'; ok = $false; detail = "$_" })
    Write-Host "FOUT onverwacht: $_" -ForegroundColor Red
}
finally {
    $failed = @($results | Where-Object { -not $_.ok })
    $sha = try { (Get-FileHash $Msi -ErrorAction Stop).Hash } catch { $null }
    $report = [pscustomobject]@{
        msi = $Msi; sha256 = $sha; productCode = $newCode; productVersion = $newVersion; upgradeFrom = $UpgradeFrom
        when = (Get-Date).ToString('s'); passed = $results.Count - $failed.Count; failed = $failed.Count; checks = $results
    }
    $report | ConvertTo-Json -Depth 4 | Set-Content -Encoding utf8 (Join-Path $LogDir 'test-report.json')
    Write-Host "`n$($report.passed) geslaagd, $($report.failed) gefaald. Rapport: $(Join-Path $LogDir 'test-report.json')"
}
if ($failed.Count) { exit 1 }
