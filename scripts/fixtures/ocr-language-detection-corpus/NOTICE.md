# OCR language evidence corpus

This is a **small calibration corpus**, not a representative sample of books.
`word-counts.tsv` contains word-frequency statistics, **not** the texts,
translations or excerpts in their original order. UTF-8, LF, one row per
EVB language. The fields are language code, one bag of training words, then
one bag per held-out 50-word window. Every bag lists sorted distinct words;
`word:3` means three occurrences, and singletons omit their counts. No
cross-word sequences, punctuation, sentences or source layout are stored.
Only the second column may be used to generate profiles.

To reproduce the statistics, take whole trailing paragraphs (verses for the
two editions) until there are at least 470 whitespace tokens, **before**
feature extraction or folding. With `ocrLanguageWords`, lowercase and count
the remaining training words and the separate held-out windows of 50 words,
dropping the final incomplete window. Sort each bag by UTF-16 code unit.
The benchmark permutes the words deterministically within each window for
synthetic rendering. The classifier uses features within words, not word
order. A test on this split measures one domain; it does not replace testing
on books.

* 34 translations of the Universal Declaration of Human Rights from the
  [udhr 6.0.0 archive](https://registry.npmjs.org/udhr/-/udhr-6.0.0.tgz)
  (SHA-256 `132b50c2d16a68d485289b81aab9e04855af0795463d9bcd471ab47024181c9d`).
  Source: [OHCHR translation project](https://www.ohchr.org/en/human-rights/universal-declaration).
  The [distributor](https://github.com/wooorm/udhr/tree/d3d38276c91668df9ac4e33e5dac7cd3a14c12b2)
  distributes its encodings under MIT (see LICENSE-udhr). The figures
  here are derived counts, not a claim about rights to republish any translation. Used the prose paragraphs and list items from
  `declaration/<code>.html`, without titles or article numbers. File stems:
  ara=arb, deu=deu_1996, ell=ell_monotonic, nor=nob, por=por_PT, ron=ron_2006,
  sqi=als, srp=srp_cyrl; otherwise the EVB code. In particular, modern Greek
  in polytonic spelling is **not** used as Ancient Greek training data.
* grc: Luke 1–2, [1904 Patriarchal Greek New Testament](https://ebible.org/find/details.php?id=grcbyz),
  public domain, from [grcbyz_vpl.txt](https://ebible.org/Scriptures/grcbyz_vpl.zip)
  (SHA-256 `30f8c27617650023f8dba3dd6b3af6a4abe54eac6921053daedfbf9b0cc7d62a`).
* syr: Luke 1–2, [British and Foreign Bible Society, 1905, Peshitta](https://www.crosswire.org/sword/modules/ModInfo.jsp?modName=Peshitta),
  public domain, courtesy John Richards. [Plain text mirror](https://raw.githubusercontent.com/scrollmapper/bible_databases/master/formats/txt/Peshitta.txt)
  (SHA-256 `2bf17c3add3ef52ea2d6840b41102cece46db6a3859282b6d44b1b85420e819b`).

Whitespace was collapsed; verse identifiers, LRM, RLM and soft hyphens were
removed. The final file digest is pinned in the generator. No books from any
private collection are included. No download is needed for the text benchmark.
