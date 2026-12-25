# Návod: spojenie dvoch PC

Rovnaký program beží na oboch PC. Netreba účet ani cloud, počítače sa spájajú
priamo cez domácu sieť.

## 1. Čo potrebuješ

- Na oboch PC 64-bitový Windows 10 (verzia 1803 alebo novšia) alebo Windows 11.
  Zistíš to cez `Win + R` a `winver`. Na Windows 7 a 8 program nepôjde.
- Oba PC v tej istej sieti. Najlepší je kábel Cat5e do toho istého routera. Wi-Fi
  stačí, ale nie sieť pre hostí.

## 2. Otvor program na oboch PC

1. Vytvor priečinok `C:\usync` a stiahni doň `UltraSync.exe` z
   [Releases](https://github.com/Richie11747/ultrasync/releases). Potom ho už
   nepresúvaj.
2. Otvor ho dvojklikom. Program nie je podpísaný, preto môže Windows varovať:
   *Ďalšie informácie* → *Napriek tomu spustiť*.
3. Klikni na **Povoliť** a v otázke Windowsu potvrď **Áno**.

## 3. Spoj ich (iba raz)

1. Na jednom PC počkaj, kým sa objaví druhý, a klikni na **Spojiť**.
2. Na oboch sa ukáže 6-miestny kód. Ak je rovnaký, na oboch klikni na **Kódy sú
   rovnaké**.

Keď sa PC nenájde, na druhom spusti `ipconfig`, pozri *IPv4* a túto adresu zadaj
pod **Nenašiel sa?**.

## 4. Čo zapnúť v Nastaveniach

- **Spúšťať s Windowsom** na oboch PC, aby sa spájali samy.
- **Neuspávať tento PC** na tom, ktorý má byť stále dostupný.
- **Spúšťať príkazy zo spárovaných PC** na tom, ktorý má pomáhať. Druhý PC tým
  získa plnú kontrolu nad tvojím účtom, preto iba medzi vlastnými počítačmi.

Keď okno zavrieš, UltraSync beží ďalej ako ikona pri hodinách.

## Čo to vie

**Priečinky.** Vyber priečinok na jednom PC a na druhom potvrď, kam ho dať.
Odvtedy je na oboch rovnaký. Dá sa zvoliť aj jednosmerná záloha.

- Ak ten istý súbor zmeníš na oboch PC, ostanú obe verzie. Staršia dostane do
  názvu meno PC a čas.
- Zmazané a prepísané súbory ostanú 30 dní. Vrátiš ich cez **Možnosti** →
  **Staré verzie**.
- Keď naraz zmizne veľa súborov, program sa najprv opýta.
- Nezdieľaj priečinok, ktorý už synchronizuje OneDrive alebo podobný program.
- Program je nový. Dôležité súbory maj zálohované aj inde.

**Súbory.** Pretiahni ich do okna a zvoľ **Poslať**. Na druhom PC sa objavia v
priečinku pre prijaté súbory.

**Schránka.** Zapni ju v časti **Súbory** na oboch PC. Text alebo obrázok
skopíruješ na jednom a vložíš na druhom. Súbory sa cez schránku zatiaľ neprenášajú.

**Úlohy.** Príkaz, napríklad `npm test`, beží na druhom PC v kópii projektu a
zmenené súbory sa vrátia. Potrebné nástroje, napríklad Node.js, musia byť
nainštalované aj tam. Úloha na pozadí beží ďalej, aj keď tento PC vypneš.

**Videá.** Premena na MP4, o ktorú sa podelia oba PC. Na druhom musí byť v
Nastaveniach zapnuté **Premieňať tu videá**.

**AI.** Stiahni model a klikni na **Spustiť**. Ak sa nezmestí na jeden PC, rozdelí
sa na oba. Pridáva to **pamäť, nie rýchlosť**.

**Napájanie.** Druhý PC sa dá uspať, reštartovať, vypnúť a zobudiť. Na zobudenie
musí mať v BIOS-e zapnuté *Wake on LAN* a byť pripojený káblom.

## Claude Code

Stiahni do `C:\usync` aj `usync.exe` a do súboru `CLAUDE.md` v projekte pridaj:

    Run heavy commands (builds, test suites) through the helper PC:
    C:\usync\usync.exe run --auto -- <command>
    Files in .gitignore are not copied there. Bring back ignored results with
    --get <path>.

Druhý PC sa použije, len keď je tento vyťažený.

## Keď niečo nejde

| Problém | Riešenie |
|---|---|
| PC sa nenájdu | Na oboch klikni na **Povoliť**. Potom skús zadať adresu ručne. |
| Druhý PC je vypnutý, hoci beží | Musí na ňom bežať UltraSync a PC nesmie spať. |
| Rôzne verzie | Na oboch: **Nastavenia** → **Hľadať aktualizáciu** → **Reštartovať UltraSync**. |
| Pomalé spojenie | **Nastavenia** → **Skontrolovať**. Pri 100 Mbit/s vymeň kábel alebo port. |
| Port používa iný program | Zavri staré čierne okno `usync`. |
| Okno sa otvorí v prehliadači | Chýba WebView2. Všetko funguje aj tak, iba nejde pretiahnuť súbor do okna. |
