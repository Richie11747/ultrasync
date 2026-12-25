# Návod: spojenie dvoch PC

Rovnaký program beží na oboch PC. Netreba účet ani cloud, počítače sa spájajú
priamo cez domácu sieť.

## 1. Otvor program na oboch PC

Potrebuješ 64-bitový Windows 10 (verzia 1803 alebo novšia) alebo Windows 11 a oba
PC v tej istej sieti. Najlepší je kábel do toho istého routera.

1. Vytvor priečinok `C:\usync` a stiahni doň `UltraSync.exe` z
   [Releases](https://github.com/Richie11747/ultrasync/releases). Potom ho už
   nepresúvaj.
2. Otvor ho dvojklikom. Program nie je podpísaný, preto môže Windows varovať:
   *Ďalšie informácie* → *Napriek tomu spustiť*.
3. Klikni na **Povoliť** a v otázke Windowsu potvrď **Áno**.

## 2. Spoj ich (iba raz)

1. Na jednom PC počkaj, kým sa objaví druhý, a klikni na **Spojiť**.
2. Na oboch sa ukáže 6-miestny kód. Ak je rovnaký, na oboch klikni na **Kódy sú
   rovnaké**.

Keď sa PC nenájde, na druhom spusti `ipconfig`, pozri *IPv4* a túto adresu zadaj
pod **Nenašiel sa?**.

## 3. Zapni pomocníka

Na PC, ktorý má pracovať za ten druhý, otvor **Nastavenia** a zapni **Tento PC
pomáha**. Druhý PC tým získa plnú kontrolu nad tvojím účtom, preto to zapínaj iba
medzi vlastnými počítačmi.

Na hlavnom PC stačí zapnúť **Spúšťať s Windowsom**. Keď okno zavrieš, UltraSync
beží ďalej ako ikona pri hodinách.

## Čo to vie

**Poslať súbory.** Pretiahni ich do okna. Alebo v Nastaveniach zapni **Posielať
pravým tlačidlom** a v Prieskumníkovi použi *Odoslať* → *Druhý PC*.

**Spoločné priečinky.** Vyber priečinok a na druhom PC potvrď, kam ho dať. Odvtedy
je na oboch rovnaký. Dá sa zvoliť aj jednosmerná záloha.

- Ak ten istý súbor zmeníš na oboch PC, ostanú obe verzie.
- Zmazané a prepísané súbory vrátiš do 30 dní: **Možnosti** → **Ukázať prepísané a
  zmazané súbory**.
- Keď naraz zmizne veľa súborov, program sa najprv opýta.
- Nezdieľaj priečinok, ktorý už synchronizuje OneDrive alebo podobný program.
- Program je nový. Dôležité súbory maj zálohované aj inde.

**Spustiť na druhom PC.** Vyber priečinok projektu a napíš príkaz, napríklad
`npm test`. Beží na druhom PC a zmenené súbory sa vrátia samy. Tento PC môžeš
medzitým vypnúť. Potrebné nástroje, napríklad Node.js, musia byť aj tam.

**Druhý PC je vypnutý?** Súbory aj príkazy počkajú a odídu, len čo sa zapne. Súbory
čakajú, kým je UltraSync otvorený, príkazy aj po reštarte.

**Schránka.** Zapni ju v Nastaveniach na oboch PC. Text alebo obrázok skopíruješ na
jednom a vložíš na druhom.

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
