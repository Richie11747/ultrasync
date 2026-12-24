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
   nepresúvaj, povolenie vo firewalle platí pre toto miesto.
3. Nainštaluj [Visual C++ runtime](https://aka.ms/vs/17/release/vc_redist.x64.exe).
4. Otvor `usync.exe` dvojklikom. Program nie je podpísaný, preto môže Windows
   varovať: *Ďalšie informácie* → *Napriek tomu spustiť*.
5. Zvoľ **1** a potvrď správcovské okno. Má sa zobraziť `Allowed.`
6. Zvoľ **5**. Riadky s `!` hovoria, čo treba opraviť.

## 4. Spáruj PC (iba raz)

1. Na PC 2 zvoľ **2**. Čaká na druhý počítač.
2. Na PC 1 zvoľ **3** a stlač Enter.
3. Na oboch sa ukáže 6-miestny kód. Ak je rovnaký, na oboch napíš `y`. Ak nie je,
   napíš `n`.

## 5. Over spojenie

1. Na PC 2 zvoľ **4** a okno nechaj otvorené. Toto rob pri každom použití.
   PC 2 sa nesmie uspať.
2. Na PC 1 zvoľ **6**. Uvidíš druhý PC, jeho pamäť a rýchlosť spojenia.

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

## 7. Premena videa na oboch PC

Tu druhý PC naozaj skráti čas.

1. Na oboch PC otvor PowerShell a spusti `winget install Gyan.FFmpeg`. Potom
   `usync.exe` zavri a znova otvor.
2. Na PC 2 zvoľ **10** (iba raz). Tým dovolíš PC 1 spúšťať na ňom ffmpeg.
3. Na PC 2 zvoľ **4** a okno nechaj otvorené.
4. Na PC 1 zvoľ **9** a pretiahni video do okna. Výsledok sa uloží vedľa
   pôvodného videa s koncovkou `-converted.mp4`.

Na konci uvidíš, koľko kusov urobil ktorý PC. Pre porovnanie s jedným PC spusti
v PowerShelli:

    C:\usync\usync.exe video film.mp4 jeden-pc.mp4 --alone

Rovnako sa dá rozdeliť práca s mnohými súbormi, napríklad zmenšenie fotiek:

    C:\usync\usync.exe map --to male --ext jpg fotky\*.png -- ffmpeg -i {in} -vf scale=1920:-1 {out}

## Keď niečo nejde

| Problém | Riešenie |
|---|---|
| PC sa nenájdu | Na PC 2 spusti `ipconfig` a pozri *IPv4*. Na PC 1 pri voľbe **3** zadaj túto adresu. |
| Stále sa nespoja | Na oboch zopakuj voľbu **1**. Skontroluj, že sú v tej istej sieti a že cudzí antivírus program neblokuje. |
| Druhý PC je `offline` | Na PC 2 musí bežať voľba **4** a PC nesmie spať. |
| Sieť má iba 100 Mbit/s | Vymeň kábel alebo skús iný port. |
| `ffmpeg is not allowed there` | Na PC 2 zvoľ **10**. |
| Verzie nesedia (`protocol`) | Na oboch PC musí byť rovnaká verzia programu. |
| Chýba Visual C++ runtime | Bod 3.3. |
| `not enough memory` | Zavri programy alebo zvoľ menší model. |
