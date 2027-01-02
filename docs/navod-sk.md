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

## Tichý pomocník

Ak pri druhom PC už nikto nesedí, môže pracovať iba pre tvoj hlavný: bez klávesnice,
bez monitora a bez prihlasovania. Táto časť je nová, na začiatku si nechaj dôležité
súbory zálohované aj inde.

1. Najprv oba PC spoj a over, že sa vidia.
2. Na druhom PC otvor **Nastavenia** → **Urobiť z tohto PC tichého pomocníka** a
   potvrď **Áno**. Musí byť pripojený káblom.
3. Ďalej ho už ovládaš iba z hlavného PC. Node, Git, Claude Code aj nové verzie
   UltraSyncu si vezme odtiaľ sám.

Zobudí sa spolu s hlavným PC a po 10 minútach bez práce zaspí. Ak sa nezobudí, zapni
v jeho BIOS-e *Wake on LAN*. Príkazy na ňom nevidia súbory ľudí ani domácu sieť, iba
kópiu projektu a internet. Prijaté súbory sú v `C:\ProgramData\UltraSync\files`.

Testy, lint, kontrola typov aj `next build` na ňom idú. Na build si pomocník najprv
zamkne pred príkazmi každý jeden súbor ľudí, čo po prvom zapnutí chvíľu trvá.

Späť na bežný PC: otvor na ňom UltraSync → **Urobiť z neho bežný PC**. Prijaté súbory
ostanú.

## Nočná zmena

Claude Code môže na druhom PC pokračovať v tvojej práci, aj keď hlavný PC zavrieš.
Projekt musí byť v gite.

1. Iba raz: na hlavnom PC spusti `claude setup-token` a čo vypíše, vlož v UltraSyncu
   do **Nastavenia** → **Claude na …**. Uloží sa sám a ukáže sa **Prihlásený**.
   Ak nie, klikni na **Uložiť**.
2. Klikni na **Odovzdať prácu**, vyber rozrobenú reláciu alebo napíš novú úlohu.
3. Počkaj, kým sa ukáže **Laptop môžeš zavrieť**.
4. Ráno si pozri výsledok: **Ukázať zmeny**, **Prevziať** alebo **Pokračovať s
   Claudom**. Zmeny sú v novej git vetve, tvoje súbory sa neprepíšu.

Claude tam pracuje sám a čo by si musel schváliť, to sa zamietne. Čerpá z tvojho
bežného limitu. Súbory, ktoré vyzerajú ako heslá (`.env`), sa neposielajú, kým to pre
projekt nepovolíš.

## Veľká kontrola a záloha projektov

Keď dorobíš, druhý PC sám spustí testy a build. Limit Claude to nečerpá.

1. V časti **Veľká kontrola** klikni na **Pridať projekt** a vyber jeho priečinok.
2. Zaškrtni, čo sa má spúšťať, a klikni na **Uložiť**.
3. Po 10 minútach bez zmeny sa kontrola spustí sama. Ak chceš laptop zavrieť skôr,
   klikni na **Skontrolovať teraz** a počkaj, kým sa ukáže **Laptop môžeš zavrieť**.
4. Zelená znamená, že je všetko v poriadku. Na červenú klikni a uvidíš, čo zlyhalo.
   **Opraviť cez Clauda** chybu odovzdá Claudovi a oprava príde ako nová git vetva.

Keď medzitým spustíš iný príkaz, kontrola sa preruší a neskôr začne znova. Súbory ako
`.env` sa neposielajú, preto niektorý build môže zlyhať iba kvôli nim. Taký krok vypni
v **Možnostiach**.

**Záloha s gitom** obsahuje všetky vetvy, odložené (stash) aj rozrobené zmeny. Robí sa
najviac raz za hodinu do priečinka `UltraSync backup` v tvojom profile a odtiaľ ide na
druhý PC. Na tichom pomocníkovi je v `C:\ProgramData\UltraSync\files`. Obnova:

    git clone "projekt.bundle" obnoveny-projekt

Rozrobené zmeny sú potom vo vetve `origin/usync-backup/unfinished`.

## Všetky kontroly jedným príkazom

Stiahni do `C:\usync` aj `usync.exe` a v priečinku projektu spusti:

    C:\usync\usync.exe check

Typy, lint, formát a testy sa rozdelia medzi oba PC. Na konci uvidíš, čo zlyhalo a
prečo. Prvýkrát si druhý PC inštaluje balíčky a zatiaľ všetko beží tu. Druhému PC sa
verí, až keď oba dvakrát povedali to isté.

Testy v prehliadači (Playwright) rozdelíš medzi oba PC takto:

    C:\usync\usync.exe check --browser

Prvé behy môžu trvať dlhšie, lebo UltraSync zisťuje, či súbory s testami na seba
nadväzujú. Rozdelenie, v ktorom všetko prešlo, potom používa stále. Ak dve nevyjdú,
testy nedelí a spustí ich všetky na druhom PC.

Kým pracuješ, druhý PC robí kontroly dopredu. Keď sa potom opýtaš, výsledok je často
hotový hneď.

## Keď hráš

Zapni **Nastavenia** → **Dať prednosť hrám**. UltraSync potom sám spozná, že hráš:

- `usync check`, `usync run --auto` a kontroly od Clauda idú na druhý PC, ak ich vie.
- Čo musí ostať tu (VS Code, Claude, Node, Cargo), beží, iba keď hra nechá miesto.
- Keď je voľných menej ako 15 % pamäte, tieto programy hre uvoľnia tú, ktorú práve
  nepoužívajú.
- Claude sa s tvojou ďalšou správou dozvie, že hráš, a dlhé príkazy má poslať na druhý PC.
  Ak tam chýba potrebný program, príkaz beží tu.
- Ak je Claude na druhom PC prihlásený (pozri Nočná zmena), pri dlhšej práci sa ťa raz
  opýta, či v nej má pokračovať tam. Claude a VS Code potom môžeš na tomto PC zavrieť.
- V okne vidíš, koľko práce druhý PC pri hre zobral.
- 20 sekúnd po odchode z hry je všetko ako predtým.

Pomáha to, iba keď popri hre beží aj iná práca. Hra, ktorá beží sama, sa nezrýchli.
Druhý PC jej nepožičia grafiku ani pamäť. Prehliadač a hlasový čet ostanú, ako sú.

**Najprv skontroluj šetrič energie.** Windows 11 ho vie mať zapnutý, aj keď je notebook v
nabíjačke, a UltraSync ti to v okne napíše. Vypneš ho po kliknutí na ikonu batérie vpravo
dole. V skúšobnej hre to pridalo skoro polovicu FPS (z 80 na 119). Notebook potom viac
hreje a môže viac hučať.

## Claude Code

Spusti raz `C:\usync\usync.exe claude on` a otvor novú reláciu. Claude potom sám
použije `usync check` a kontroly cez `npm` a `npx` mu prídu z toho PC, ktorý ich má
skôr. Limit Claude to nečerpá. Príkaz
`claude off` všetko vráti.

S príkazom `claude guard` sa Claude navyše pred koncom práce dozvie, čo bolo predtým v
poriadku a teraz nie je. Každú chybu dostane raz. Čaká na to najviac 15 sekúnd.

Funguje to v nástroji Bash. V PowerShelli sa spustí obyčajný npm.

## Keď niečo nejde

| Problém | Riešenie |
|---|---|
| PC sa nenájdu | Na oboch klikni na **Povoliť**. Potom skús zadať adresu ručne. |
| Dvojklik ukáže starú verziu | Stará ešte beží. Pri hodinách klikni pravým na jej ikonu → **Ukončiť** a otvor novú. Od verzie 0.8 sa to stane samo. |
| „Je v tejto sieti, ale UltraSync na ňom neodpovedá“ | Otvor na ňom UltraSync. Ak má tmavú obrazovku, iba spí: klikni na **Zobudiť**. |
| „V tejto sieti ho nevidno“ | Skús **Zobudiť**. Ak nepomôže, zapni ho tlačidlom a skontroluj, či jeho kábel vedie do toho istého routera. |
| Vypnutý PC sa nedá zobudiť | Po vypnutí to Windows nepodporuje. Nabudúce ho radšej **uspi**. |
| Rôzne verzie | Na oboch: **Nastavenia** → **Hľadať aktualizáciu** → **Reštartovať UltraSync**. |
| Pomalé spojenie | **Nastavenia** → **Skontrolovať**. Pri 100 Mbit/s vymeň kábel alebo port. |
| Port používa iný program | Zavri staré čierne okno `usync`. |
| Okno sa otvorí v prehliadači | Chýba WebView2. Všetko funguje aj tak, iba nejde pretiahnuť súbor do okna. |
