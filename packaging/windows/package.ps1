# Bouwt de Windows-installer: dist\Crovus-<versie>-windows-x64.msi
# bron: Web2Print RS packaging/windows/package.ps1 (aangepast: PDFium via CROVUS_PDFIUM_LIB)
#
# Nodig (projectlokaal, geen beheerdersrechten):
#   .NET 8 SDK en WiX 5 (dotnet tool install wix --version 5.0.2 --tool-path <map>), met extensies
#   WixToolset.UI.wixext/5.0.2 en WixToolset.Util.wixext/5.0.2.
#   -PdfiumDir  map met pdfium-binaries: bin\pdfium.dll en lib\pdfium.dll.lib (ook de build zet CROVUS_PDFIUM_LIB hierop)
#   -QpdfDir    uitgepakte qpdf msvc64-release (bin\qpdf.exe + dll's)
#   -Wix        pad naar wix.exe (standaard: wix uit PATH)
#   Ondertekenen (optioneel): -CertThumbprint <vingerafdruk>; zonder certificaat toont SmartScreen een waarschuwing.
#   -BuildNumber (optioneel, bv. CI-runnummer): komt als 4e veld in de MSI-versie (1.0.0.42, zichtbaar in
#               Apps en onderdelen) en in de bestandsnaam (Crovus-1.0.0-rc.1-b42-windows-x64.msi).
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$PdfiumDir,
    [Parameter(Mandatory)][string]$QpdfDir,
    [string]$Wix = 'wix',
    [string]$CertThumbprint,
    [string]$TimestampUrl = 'http://timestamp.digicert.com',
    [ValidateRange(0, 65535)][int]$BuildNumber = -1
)
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
$crate = Resolve-Path (Join-Path $here '..\..')
$version = (Select-String -Path (Join-Path $crate 'Cargo.toml') -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value

# Release-build; build.rs van crates\docs linkt PDFium op Windows via deze variabele.
$env:CROVUS_PDFIUM_LIB = Join-Path $PdfiumDir 'lib'
Push-Location $crate
try { cargo build --release --locked --bin crovus; if ($LASTEXITCODE -ne 0) { throw 'cargo build faalde' } } finally { Pop-Location }

$stage = Join-Path $here 'stage'
$dist = Join-Path $here 'dist'
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force $stage, $dist, "$stage\licenses", "$stage\third-party\qpdf\bin" | Out-Null

# Programma, pdfium.dll naast de exe, VC-runtime (app-local) en qpdf met zijn dll's (de server vindt hem in third-party\qpdf\bin).
Copy-Item (Join-Path $crate 'target\release\crovus.exe') $stage
Copy-Item (Join-Path $PdfiumDir 'bin\pdfium.dll') $stage
Copy-Item "$QpdfDir\bin\vcruntime140.dll", "$QpdfDir\bin\vcruntime140_1.dll" $stage
Copy-Item "$QpdfDir\bin\qpdf.exe", "$QpdfDir\bin\*.dll" "$stage\third-party\qpdf\bin" -Force
Copy-Item (Join-Path $crate 'config.example.toml') "$stage\config.toml"
Copy-Item (Join-Path $crate 'packaging\icons\crovus.ico') $stage
Copy-Item (Join-Path $PdfiumDir 'LICENSE') "$stage\licenses\PDFium-LICENSE.txt"
# Crovus zelf: AGPL-3.0-only; broncode op https://github.com/Amused-Crow/crovus
Copy-Item (Join-Path $crate 'LICENSE') "$stage\licenses\Crovus-LICENSE.txt" -ErrorAction Stop
# qpdf (Apache-2.0) levert in de msvc64-zip geen licentietekst mee. LICENSE.txt en NOTICE.md komen uit de qpdf-repository
# (tag v12.4.2, packaging\windows\third-party\qpdf), plus een melding voor de statisch meegelinkte zlib en libjpeg.
$qp = Join-Path $here 'third-party\qpdf'
$qpdfText = foreach ($f in 'LICENSE.txt', 'NOTICE.md', 'BUNDLED.txt') { "===== $f =====`r`n" + (Get-Content (Join-Path $qp $f) -Raw -Encoding utf8 -ErrorAction Stop).TrimEnd() + "`r`n" }
[IO.File]::WriteAllText("$stage\licenses\qpdf-LICENSE.txt", ($qpdfText -join "`r`n"), (New-Object Text.UTF8Encoding $false))

# THIRD-PARTY-NOTICES.txt: elke Rust-crate die in crovus.exe wordt meegelinkt (normale afhankelijkheden voor Windows x64,
# zonder build-, dev- en proc-macro-takken), met licentie en de licentieteksten uit de crate zelf. Heeft een crate geen eigen
# licentiebestand, dan kiezen we uit een OR-expressie een licentie waarvan de standaardtekst in third-party\licenses staat.
# MPL-2.0-crates krijgen een verwijzing naar de broncode (MPL 2.0 artikel 3.2). De build stopt bij elk gat.
Push-Location $crate
try {
    $tree = cargo tree -p crovus -e normal,no-proc-macro --target x86_64-pc-windows-msvc --prefix none --format '{p}' --locked
    if ($LASTEXITCODE -ne 0) { throw 'cargo tree faalde' }
    $metaJson = cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc
    if ($LASTEXITCODE -ne 0) { throw 'cargo metadata faalde' }
} finally { Pop-Location }
$meta = ($metaJson -join "`n") | ConvertFrom-Json
$workspaceNames = @($meta.packages | Where-Object { $meta.workspace_members -contains $_.id } | ForEach-Object name)
$stdDir = Join-Path $here 'third-party\licenses'
$standard = [ordered]@{ 'Apache-2.0' = 'Apache-2.0.txt'; '0BSD' = '0BSD.txt' }
$usedStandard = @{}
$crates = $tree | Where-Object { $_ } | ForEach-Object { ($_ -replace '\s*\(.*$', '').Trim() } | Sort-Object -Unique
$notice = [System.Text.StringBuilder]::new()
[void]$notice.AppendLine("Crovus $version - third-party notices / meldingen van derden")
[void]$notice.AppendLine('Crovus bevat de onderstaande opensourcecomponenten, met hun licentie en licentieteksten.')
[void]$notice.AppendLine('Bij "A OR B" geldt de vermelde gekozen licentie, of anders elk van de licenties waarvan de tekst volgt.')
[void]$notice.AppendLine('Zie ook PDFium-LICENSE.txt en qpdf-LICENSE.txt in deze map.')
$count = 0; $fallback = @()
foreach ($c in $crates) {
    $name, $ver = $c -split ' v', 2
    if ($workspaceNames -contains $name) { continue }
    $pkg = @($meta.packages | Where-Object { $_.name -eq $name -and $_.version -eq $ver })
    if ($pkg.Count -ne 1) { throw "crate ${c}: $($pkg.Count) treffers in cargo metadata, verwacht 1" }
    $pkg = $pkg[0]
    if (-not $pkg.license -and -not $pkg.license_file) { throw "crate $c heeft geen licentie in Cargo.toml" }
    $dir = Split-Path $pkg.manifest_path
    $files = @(Get-ChildItem -LiteralPath $dir -File | Where-Object { $_.Name -match '^(LICEN[CS]E|COPYING|NOTICE|COPYRIGHT|UNLICENSE)([-_.].*)?$' } | Sort-Object Name)
    if ($pkg.license_file) { $lf = Join-Path $dir $pkg.license_file; if (Test-Path -LiteralPath $lf) { $files += Get-Item -LiteralPath $lf } else { throw "crate ${c}: license_file $($pkg.license_file) ontbreekt" } }
    $files = @($files | Sort-Object FullName -Unique)
    # Alleen echte licentieteksten bepalen of een standaardtekst nodig is; NOTICE/COPYRIGHT gaan wel mee.
    $licenseTexts = @($files | Where-Object { $_.Name -match '^(LICEN[CS]E|COPYING|UNLICENSE)' -or ($pkg.license_file -and $_.Name -eq (Split-Path $pkg.license_file -Leaf)) })
    $count++
    [void]$notice.AppendLine(); [void]$notice.AppendLine('##### component #####')
    [void]$notice.AppendLine("$name $ver - $(if ($pkg.license) { $pkg.license } else { "zie $($pkg.license_file)" })")
    if ($pkg.authors) { [void]$notice.AppendLine("Auteurs / authors: $($pkg.authors -join ', ')") }
    if ($pkg.repository) { [void]$notice.AppendLine("Bron / source: $($pkg.repository)") }
    if ("$($pkg.license)" -match 'MPL') {
        [void]$notice.AppendLine("Broncode van deze versie (MPL-2.0, ongewijzigd) / source code of this version: https://crates.io/api/v1/crates/$name/$ver/download")
    }
    if (-not $licenseTexts) {
        if ("$($pkg.license)" -match '\bAND\b') { throw "crate $c ($($pkg.license)) heeft geen licentiebestand en een AND-expressie" }
        # Alleen een volledige OR-tak telt (dus niet 'Apache-2.0' uit 'Apache-2.0 WITH LLVM-exception').
        $branches = "$($pkg.license)" -split '\s+OR\s+|/' | ForEach-Object { $_.Trim().Trim('(', ')').Trim() }
        $pick = $standard.Keys | Where-Object { $branches -contains $_ } | Select-Object -First 1
        if (-not $pick) { throw "crate $c ($($pkg.license)) heeft geen licentiebestand en geen standaardtekst voor die licentie" }
        $usedStandard[$pick] = $true; $fallback += $c
        [void]$notice.AppendLine("Gekozen licentie / chosen licence: $pick (geen licentiebestand in het crate-pakket; standaardtekst in de bijlage onderaan)")
    }
    foreach ($f in $files) { [void]$notice.AppendLine(); [void]$notice.AppendLine("--- $($f.Name) ---"); [void]$notice.AppendLine((Get-Content -LiteralPath $f.FullName -Raw -Encoding utf8 -ErrorAction Stop).TrimEnd()) }
}
foreach ($k in $usedStandard.Keys) {
    [void]$notice.AppendLine(); [void]$notice.AppendLine(('#' * 78))
    [void]$notice.AppendLine("Bijlage / appendix: standaardtekst $k")
    [void]$notice.AppendLine((Get-Content -LiteralPath (Join-Path $stdDir $standard[$k]) -Raw -Encoding utf8 -ErrorAction Stop).TrimEnd())
}
[IO.File]::WriteAllText("$stage\licenses\THIRD-PARTY-NOTICES.txt", $notice.ToString(), (New-Object Text.UTF8Encoding $false))
Write-Host "THIRD-PARTY-NOTICES.txt: $count crates, $($fallback.Count) met standaardtekst ($($usedStandard.Keys -join ', '))"
# Inhoudscontrole, niet alleen bestandsgrootte.
$nt = [IO.File]::ReadAllText("$stage\licenses\THIRD-PARTY-NOTICES.txt")
if ($count -lt 50) { throw "verdacht weinig crates in de notices: $count" }
if (([regex]::Matches($nt, '(?m)^##### component #####\r?$')).Count -ne $count) { throw 'aantal componentsecties klopt niet' }
if ($usedStandard.Count -and $nt -notmatch 'Bijlage / appendix') { throw 'bijlage met standaardteksten ontbreekt' }
$qt = [IO.File]::ReadAllText("$stage\licenses\qpdf-LICENSE.txt")
if ($qt -notmatch 'END OF TERMS AND CONDITIONS' -or $qt -notmatch 'Jay Berkenbilt') { throw 'qpdf-LICENSE.txt is onvolledig' }
if ((Get-Item "$stage\licenses\PDFium-LICENSE.txt").Length -lt 500) { throw 'PDFium-LICENSE.txt is onvolledig' }
# Handleidingen in <installatiemap>\docs; ontbreekt er een, dan stopt de build.
New-Item -ItemType Directory -Force "$stage\docs" | Out-Null
foreach ($g in 'admin-guide.en.md', 'admin-guide.nl.md', 'quick-guide.en.md', 'quick-guide.nl.md', 'quick-guide.de.md') { Copy-Item (Join-Path $crate "content\$g") "$stage\docs" -ErrorAction Stop }

function Sign-File([string]$path) {
    if (-not $CertThumbprint) { return }
    & signtool.exe sign /sha1 $CertThumbprint /fd SHA256 /tr $TimestampUrl /td SHA256 /d 'Crovus' $path
    if ($LASTEXITCODE -ne 0) { throw "ondertekenen faalde: $path" }
}
Sign-File "$stage\crovus.exe"

# WiX/MSI kent alleen numerieke versies: 1.0.0-rc.1 wordt 1.0.0 (AllowSameVersionUpgrades: rc -> final werkt).
# Een buildnummer wordt het 4e veld: Windows toont het, maar vergelijkt bij upgrades alleen de eerste drie,
# dus elke build vervangt de vorige van dezelfde versie (nieuwe ProductCode per build).
# Bewuste beperking: daardoor kan ook een oudere build (1.0.0.41) over een nieuwere (1.0.0.42) heen; een echte
# downgrade-blokkade vraagt een hogere versie in de eerste drie velden (Cargo.toml).
$msiVersion = $version -replace '-.*$', ''
$fileVersion = $version
if ($BuildNumber -ge 0) { $msiVersion = "$msiVersion.$BuildNumber"; $fileVersion = "$version-b$BuildNumber" }
$msi = Join-Path $dist "Crovus-$fileVersion-windows-x64.msi"
Push-Location $here
try {
    & $Wix build (Join-Path $here 'Crovus.wxs') -arch x64 -culture en-US `
        -ext WixToolset.UI.wixext -ext WixToolset.Util.wixext `
        -d "Version=$msiVersion" -d "Stage=$stage" -d "ProductCode=$([guid]::NewGuid())" -o $msi
    if ($LASTEXITCODE -ne 0) { throw "wix build faalde ($LASTEXITCODE)" }
} finally { Pop-Location }
# ICE38 geldt voor installaties per gebruiker; deze MSI is per machine.
& $Wix msi validate $msi -sice ICE38
if ($LASTEXITCODE -ne 0) { throw "MSI-validatie faalde ($LASTEXITCODE)" }
Remove-Item -Force -ErrorAction SilentlyContinue ([IO.Path]::ChangeExtension($msi, '.wixpdb'))
Sign-File $msi
Get-Item $msi | Select-Object FullName, Length
