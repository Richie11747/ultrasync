# Návod: spojenie dvoch PC

**PC 1** je hlavný počítač, na ktorom budeš AI používať. **PC 2** je ten druhý,
pokojne starší, ktorý požičia pamäť.

## 1. Skontroluj starší PC

Stlač `Win + R`, napíš `winver` a potvrď. Potrebuješ 64-bitový Windows 10
(verzia 1803 alebo novšia) alebo Windows 11. Na Windows 7 a 8 program nepôjde.
Model počítača ani grafická karta nie sú dôležité, dôležitá je pamäť RAM.

## 2. Zapoj sieť

Oba PC pripoj káblom do toho istého routera. Použi kábel Cat5e alebo lepší.
Wi-Fi na skúšku stačí, ale nie sieť pre hostí: tá zariadenia od seba oddeľuje.

## 3. Priprav program (na oboch PC)

1. Vytvor priečinok `C:\usync`.
2. Stiahni doň `usync.exe` z
   [Releases](https://github.com/Richie11747/ultrasync/releases). Potom ho už
   nepresúvaj, nastavenie platí pre toto miesto.
3. Otvor ho dvojklikom. Program nie je podpísaný, preto môže Windows varovať:
   *Ďalšie informácie* → *Napriek tomu spustiť*.
4. Zvoľ **1**. Program sa postupne spýta na všetko potrebné: firewall, doplnky a
   či má tento PC pomáhať druhému. **Na PC 2 odpovedz `a`, na PC 1 `n`.**

PC 2 sa potom bude hlásiť sám po každom prihlásení do Windowsu a sám sa neuspí.
Vypneš to voľbou **10**.

## 4. Spáruj PC (iba raz)

1. Na PC 2 zvoľ **2**. Čaká na druhý počítač.
2. Na PC 1 zvoľ **3** a stlač Enter.
3. Na oboch sa ukáže 6-miestny kód. Ak je rovnaký, na oboch napíš `a`. Ak nie je,
   napíš `n`.

PC 2 začne hneď pomáhať. Okno na ňom nechaj otvorené, môžeš ho minimalizovať.

## 5. Over spojenie

Na PC 1 zvoľ **6**. Uvidíš druhý PC, jeho pamäť a rýchlosť spojenia.

## 6. Vyskúšaj AI na oboch PC

Všetko na PC 1:

1. Zvoľ **7**, repozitár `Qwen/Qwen3-0.6B-GGUF`, súbor `Qwen3-0.6B-Q8_0.gguf`
   (0,6 GB).
2. Zvoľ **8**, model `Qwen3-0.6B-Q8_0`, vrstvy na druhom PC: `14`.
3. Počkaj na `Ready` a v prehliadači otvor http://127.0.0.1:8080. Pri prvom
   spustení si oba PC stiahnu AI engine, preto to trvá dlhšie.

Takto malý model by bol rýchlejší na jednom PC. Toto je iba skúška, že spolupráca
funguje. Pri skutočnom použití nechaj počet vrstiev prázdny a program rozhodne sám.

Spojenie dvoch PC pridáva **pamäť, nie rýchlosť**. Oplatí sa pri modeli, ktorý sa
na jeden PC nezmestí.

## 7. Premena videí

Na PC 1 zvoľ **9** a pretiahni do okna video alebo celý priečinok.

- **Najrýchlejšie (Enter):** každý PC premieňa celé videá na svojom grafickom
  čipe. Jedno video urobí PC 1 sám, viac videí si PC rozdelia.
- **Lepšia kvalita (`n`):** video sa rozreže a kúsky počítajú procesory oboch PC.
  Trvá to dlhšie.

Výsledky majú koncovku `-converted.mp4`. Hotové videá sa pri opakovaní preskočia.

Rovnako sa dá rozdeliť práca s mnohými súbormi, napríklad zmenšenie fotiek:

    C:\usync\usync.exe map --to male --ext jpg fotky\*.png -- ffmpeg -i {in} -vf scale=1920:-1 {out}

## 8. Príkazy na druhom PC

Preklad programu, testy a iné ťažké príkazy môžu bežať na PC 2. Výpis vidíš na
PC 1 a zmenené súbory sa vrátia.

1. Na PC 2 pri nastavení (voľba **1**) povoľ všetky príkazy, alebo spusti
   `C:\usync\usync.exe commands on`. PC 1 tým získa plnú kontrolu nad tvojím
   účtom na PC 2, preto to povoľ iba medzi vlastnými počítačmi.
2. Na PC 2 nainštaluj nástroje, ktoré projekt používa, napríklad Node.js.
3. Na PC 1 zvoľ **11**, alebo v priečinku projektu spusti:

       C:\usync\usync.exe run --auto -- npm test

**Na pozadí:** ak pri voľbe **11** na otázku o čakaní odpovieš `n`, úloha beží na
PC 2 ďalej, aj keď PC 1 vypneš. Výsledok si neskôr vyzdvihneš voľbou **12**.
PC 2 musí zostať zapnutý.

**Na oboch PC naraz:** testy, ktoré sa dajú rozdeliť na časti, si PC rozdelia:

    C:\usync\usync.exe run --parts 6 -- npx jest --shard={part}/{parts}

S `--auto` sa PC 2 použije, len keď je PC 1 vyťažený. Bez neho sa použije vždy.
Súbory z `.gitignore` a priečinky ako `node_modules` sa neposielajú.

**Claude Code:** do súboru `CLAUDE.md` v projekte pridaj:

    Run heavy commands (builds, test suites) through the helper PC:
    C:\usync\usync.exe run --auto -- <command>
    Files in .gitignore are not copied there. Bring back ignored results with
    --get <path>.

## Keď niečo nejde

| Problém | Riešenie |
|---|---|
| PC sa nenájdu | Na PC 2 spusti `ipconfig` a pozri *IPv4*. Na PC 1 pri voľbe **3** zadaj túto adresu. |
| Stále sa nespoja | Na oboch zopakuj voľbu **1**. Skontroluj, že sú v tej istej sieti a že cudzí antivírus program neblokuje. |
| Druhý PC je `offline` | Na PC 2 musí bežať voľba **4** a PC nesmie spať. |
| Sieť má iba 100 Mbit/s | Vymeň kábel alebo skús iný port. |
| `ffmpeg is not allowed there` | Na PC 2 zopakuj voľbu **1** a na otázku o pomáhaní odpovedz `a`. |
| `commands are not allowed there` | Na PC 2 spusti `C:\usync\usync.exe commands on`. |
| Verzie nesedia (`protocol`) | Na oboch PC zvoľ **13** (aktualizovať) a usync znova otvor. |
| Chýba Visual C++ runtime | Zopakuj voľbu **1** alebo ho nainštaluj [ručne](https://aka.ms/vs/17/release/vc_redist.x64.exe). |
| `not enough memory` | Zavri programy alebo zvoľ menší model. |
