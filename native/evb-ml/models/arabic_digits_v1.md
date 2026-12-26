# arabic_digits_v1.evbnet

A network of 55,381 parameters (INT8 weights) that tells Arabic-Indic digits, a slash and a
bracket from letters. `src/arabic_digits.rs` runs it and
`../evb-ocr/src/arabic_numbers` uses it. It was trained from random weights for
this project. No other model went into it.

`arabic_digits_v1.data.json` lists the fonts (version, license, SHA-256) and
every page used: archive.org identifier or library name, page and SHA-256 of the
picture 1700 pixels wide. For the judging sets it also holds the numbers read by
eye.

## Drawn pages

Random numbers, dates, section numbers, tables and notes between random words
and letters, drawn with these fonts. All are under the SIL Open Font License
1.1, except DejaVu Sans (Bitstream Vera license). No font file is part of the
model.

Alexandria, Alkalami, Almarai, Amiri, Amiri Quran, Aref Ruqaa, Baloo Bhaijaan 2, Blaka, Cairo, Cairo Play, Changa, David Libre, EB Garamond, El Messiri, Frank Ruhl Libre, Gulzar, Harmattan, Heebo, IBM Plex Sans Arabic, Jomhuria, Katibeh, Kufam, Lalezar, Lemonada, Lora, Marhey, Markazi Text, Mirza, Noto Kufi Arabic, Noto Nastaliq Urdu, Noto Serif Hebrew, Old Standard TT, PT Serif, Playpen Sans Arabic, Qahiri, Rakkas, Readex Pro, Reem Kufi, Rubik, Ruwudu, Scheherazade New, Tajawal, Vazirmatn, Zain, DejaVu Sans.

## Scanned pages

Single shapes cut from scans on archive.org of books printed before 1930. The
identifier is the last part of `https://archive.org/details/...`.

- AlmuktatafMagazine_16-11 (1892)
- AlmuktatafMagazine_20-10 (1896)
- Ethicon (1898)
- abhanfaaddnawerk00krac (1912)
- agudatshirimrecu00naum (1874)
- alamaldin03almuuoft (1882)
- albayanwaaltarif02amza (1911)
- aldurrahalghnimy00ghniuoft (1922)
- alflaylahwalayla02lnanuoft (1914)
- alishrqfmakrimal00badr (1886)
- alturuqalhukmyah00ibnquoft (1899)
- arabicmanuscript35loui (1900)
- bahariajam (1865)
- bub_gb_3OEpAAAAYAAJ (1894)
- deutscharabische00hard (1903)
- divanarifhikmetb008800 (1866)
- djamietvarikhh02rashuoft (1911)
- dvniquds00qudsuoft (1883)
- fatalmubnlishara00ibnauoft (1904)
- gulistan00sa (1877)
- hashtbihisht00amrkuoft (1909)
- histoireabrgedel0000lhom (1873)
- hmltshak00shakuoft (1908)
- hopitaldehaidar00mavrgoog (1888)
- indextoshortstor002105mbp (1929)
- kilmtarabymerat00fiskgoog (1893)
- kitaab-as-shariyat-tu-al-aza-jild-01-by-syed-muhammad-abbas-musvi-tusturi-jazairi (1875)
- kitbmanmt00junduoft (1891)
- kitbqalidaldhaha00hadduoft (1905)
- lamgrnmah01muam (1868)
- ldpd_in00033985259_006 (1909)
- leonssurlaphil00dumauoft (1878)
- lubbulalbb01awfmuoft (1906)
- maarkhotyirael01gord (1926)
- majnaladab04cheiuoft (1913)
- majnaladab05cheiuoft (1913)
- mashahirshuaraal01ubayuoft (1922)
- mmoirespourserv01frangoog (1874)
- moeursusageset1872jacouoft (1872)
- mscodex39 (1885)
- nashralbundalm02shinuoft (1900)
- originesceltica00guesgoog (1883)
- pathogenicmicro02krumgoog (1917)
- peninsulamcclel01webbgoog (1905)
- revuedestudesjui11soci (1885)
- sayyidjamalaldin00jama (1900)
- tafsralqurnaljal01khziuoft (1910)
- tajribalumamor06ibnmuoft (1909)
- talmudbavlitalmu08unse (1865)
- tarkhalrusulwaal05abaruoft (1879)
- tarkhijahngu01juvauoft (1912)
- tazkiratalshuar00dawluoft (1900)
- unset0000unse_r0s9 (1913)
- unset0002unse (1906)
- vol2grammairedel0000sagr (1898)
- yamanitsearlymed00umar (1892)
- zad-us-sabeel-ilaal-jannat-e-wsalsabeel-by-ghulam-yahya-naqvi (1887)

## Judging

Numbers in the text of the whole Arabic reader, without and with this network:

| Pages | Numbers | Without | With |
| --- | --- | --- | --- |
| Tuning, shares books with the training | 674 | 95 | 259 |
| Set C, 54 pages, seen during the work | 520 | 89 | 147 |
| Set D, 49 pages of 13 books, now a regression check | 317 | 66 | 108 |
| Set E, 11 pages of tables, judged once | 899 | 20 | 32 |

Sets C, D and E share no book with the training. On sets D and E no wrong number
was put in and no letter changed. The French, English, Hebrew and Persian pages
without Arabic-Indic digits (13 in set C, 17 in set D) stayed as they were.

Set E checks the place of the numbers. `arabicIndicAt` holds the place of each
one from the left and top in thousandths of the page. Every change stands where
the number is printed, and no right number was lost. The set also has 16 Arabic
pages with Western digits and 2 with rotated digits, and none of them changed.

## Test picture

`../../evb-ocr/tests/fixtures/arabic-index-1910.png` is a part of a page of
tarkhiguzdao00hamd (1910), which was not used for training.
