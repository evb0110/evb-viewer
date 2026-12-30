export default {
    app: {
        title: 'EVB Viewer',
        description:
            "Strumenti offline per pulire scansioni grezze e file DjVu, eseguire l'OCR, aggiungere annotazioni ed esportare PDF nel browser e su macOS, Windows, Linux e Android. Gratis e con licenza MIT.",
    },
    header: {
        nav: {
            home: 'Home',
            features: 'Funzionalità',
            docs: 'Documentazione',
        },
        github: 'GitHub',
    },
    colorMode: {
        switchToDark: 'Passa alla modalità scura',
        switchToLight: 'Passa alla modalità chiara',
    },
    footer: {
        copyright: 'Copyright © 2026 {author}',
        author: 'Eugene Barsky',
        docs: 'Documentazione',
        features: 'Funzionalità',
        viewSource: 'Vedi sorgente',
        privacy: 'Privacy',
        license: 'Licenza MIT',
        linksLabel: 'Link del sito',
        sentryAcknowledgement: {
            message: 'Grazie a Sentry per sostenere EVB Viewer attraverso il suo programma open source.',
            linkLabel: 'Scopri Sentry per l’open source',
        },
    },
    tutorials: {
        computer: 'Computer',
        phone: 'Browser mobile',
        android: 'App per Android',
        mac: 'App per Mac',
        browser: 'Browser',
        written: 'Guida scritta',
        silent: 'Video senza audio',
        english: 'Il video mostra l’interfaccia in inglese.',
        progress: 'Passaggio {current} di {count}',
        steps: 'Istruzioni',
        enlarged: 'Dettaglio ingrandito',
        previous: 'Passaggio precedente',
        next: 'Passaggio successivo',
        replay: 'Ripeti passaggio',
        speed: 'Velocità',
        expand: 'Espandi la guida',
        collapse: 'Riduci la guida',
        unavailable: 'Non è ancora disponibile una guida per questa interfaccia. Scegline un’altra.',
        failed: 'Video non disponibile. Segui le istruzioni qui sotto.',
        related: 'Guida correlata',
        layout: 'Interfaccia',
        original: 'Nel video',
        wide: 'Nella barra degli strumenti estesa, seleziona le forbici.',
        title: 'Tutorial',
        overview: 'Brevi video e istruzioni passo passo per EVB Viewer.',
        copy: 'Copia link',
        copied: 'Link copiato',
        manualCopy: 'Copia questo link manualmente:',
        search: 'Cerca un tutorial',
        empty: 'Nessun risultato. Prova con un’altra parola.',
        reset: 'Mostra tutti i tutorial',
        pages: 'Organizzare le pagine',
        reading: 'Leggere e navigare',
        scans: 'Pulire le scansioni e riconoscere il testo',
        share: 'Annotare e condividere',
        files: 'Convertire e riparare file',
        extractPages: {
            title: 'Selezionare ed estrarre pagine da un PDF',
        },
    },
    home: {
        seo: {
            title: 'App web EVB Viewer e download desktop',
            description:
                'Usa EVB Viewer sul web o scaricalo per Android, macOS, Windows o Linux. Apri scansioni, esegui il riconoscimento del testo e salva PDF ricercabili.',
            ogTitle: 'EVB Viewer per lavoro documentale web e desktop',
        },
        hero: {
            lede: 'EVB Viewer pulisce le scansioni grezze e i file DjVu, ne riconosce il testo e salva PDF ricercabili e annotabili. Funziona offline su macOS, Windows e Linux, è gratuito e con licenza MIT.',
            title: 'Trasforma le scansioni grezze in PDF ricercabili',
            iosWebApp: 'Su iPhone o iPad usa l’app web.',
            legacyWindowsWebApp: 'Su Windows 7, 8 o 8.1 usa l’app web in Firefox 115 ESR.',
            downloadFor: 'Scarica per {platform}',
            downloadInstaller: 'Scarica {installerLabel}',
            browseInstallers: 'Sfoglia tutti gli installer',
            chromeExtension: 'Estensione Chrome',
            openInBrowser: 'Usa nel browser',
        },
        film: {
            ariaLabel: 'Dopo il riconoscimento del testo tedesco del libro del 1880, EVB Viewer trova due occorrenze di «Edessa».',
            play: 'Riproduci la registrazione',
            pause: 'Metti in pausa la registrazione',
            position: 'Posizione nella registrazione',
            caption:
                'Puliamo le pagine digitalizzate di un libro del 1880, avviamo il riconoscimento del testo tedesco e cerchiamo «Edessa».',
        },
        installers: {
            loading: 'Caricamento dei link dell’ultima release...',
            error: 'Impossibile caricare gli artefatti della release in questo momento.',
            retry: 'Riprova',
            stableRelease: 'Versione stabile su GitHub',
            nightly: {
                title: 'Download Nightly',
                hint: 'Le versioni di prova possono contenere errori. Per l’uso quotidiano, scegli il download normale qui sopra.',
                androidHint: 'Su Android, per tornare alla versione stabile occorre una build stabile più recente.',
                all: 'Tutti i download e le note della versione Nightly su GitHub',
            },
            noArtifacts: 'Nessun artefatto installer trovato nell’ultima release.',
            recommended: 'Consigliato',
            mirror: 'Mirror',
            store: {
                title: 'Microsoft Store',
                detail: 'App Windows firmata da Microsoft',
                meta: 'Aggiornamenti automatici tramite Store',
                ariaLabel: 'Scarica EVB Viewer da Microsoft Store',
            },
            chromeStore: {
                title: 'Chrome Web Store',
                detail: 'Visualizzatore PDF e DjVu per Chrome',
                meta: 'Aggiornamenti automatici tramite Web Store',
                ariaLabel: 'Scarica EVB Viewer da Chrome Web Store',
            },
            packageSize: '{package} · {size}',
            android: {
                verify: 'Installa e verifica l’APK',
                certificate: 'Certificato di firma (SHA-256)',
                copy: 'Copia',
                copied: 'Copiato',
            },
            platformHint: {
                android: 'Per telefoni e tablet ARM64 con Android 10 o versioni successive.',
                macos: 'Per Mac con Apple Silicon (chip della serie M) e macOS 14 o successivo.',
                windows:
                    'Per Windows 10 (versione 1803 o successiva) e Windows 11. La maggior parte dei PC Windows usa Intel/AMD 64-bit; scegli ARM64 per dispositivi Snapdragon o ARM.',
                linux: 'Pacchetti DEB per Ubuntu 22.04, Debian 12 o successivi e derivate.',
                chrome: 'Sostituisce il visualizzatore PDF di Chrome e apre i link DjVu direttamente in Chrome 128+ e nei browser Chromium.',
                default: 'Scegli la build che corrisponde al tuo sistema operativo e processore.',
            },
            arch: {
                appleSilicon: 'Apple Silicon',
                x64: 'Intel / AMD 64-bit',
                arm64: 'ARM64',
                universal: 'Universale',
            },
            package: {
                deb: 'Pacchetto DEB',
                dmg: 'Installer DMG',
                exe: 'Installer EXE',
            },
            detail: {
                androidArm64: 'Android 10 o successivo · ARM64',
                linuxDeb: 'Pacchetto Ubuntu/Debian',
                macosArm64: 'Per Mac con chip M',
                windowsArm64: 'Per PC Snapdragon e ARM',
                windowsX64: 'Per la maggior parte dei PC Intel/AMD',
            },
        },
        features: {
            title: 'Cosa fa',
            items: {
                cleanup: {
                    title: 'Pulizia delle scansioni',
                    text: 'Raddrizza, elimina le macchie, binarizza, ritaglia e separa le pagine doppie con un motore nativo, con un confronto prima e dopo per ogni pagina.',
                },
                ocr: {
                    title: 'Riconoscimento del testo in oltre 30 lingue',
                    text: 'Con il riconoscimento ottico dei caratteri (OCR) puoi cercare e copiare il testo delle pagine scansionate.',
                },
                search: {
                    title: 'Ricerca e navigazione',
                    text: "Cerca nel testo riconosciuto su tutte le pagine, passa da un risultato all'altro e muoviti con miniature, segnalibri, schede e viste divise.",
                },
                annotate: {
                    title: 'Annotazioni nel file',
                    text: 'Evidenzia, sottolinea, barra, disegna e aggiungi note. Le annotazioni vengono salvate nel PDF stesso.',
                },
                pages: {
                    title: 'Lavoro sulle pagine',
                    text: 'Elimina, estrai, riordina, ruota e ritaglia pagine, oppure unisci PDF, file DjVu e immagini in un unico PDF.',
                },
                export: {
                    title: 'Esportazione',
                    text: 'Salva il documento in PDF, le pagine in PNG, JPG o TIFF e il testo in DOCX.',
                },
            },
        },
        audience: {
            title: 'Per chi',
            items: {
                archives: {
                    title: 'Archivi e biblioteche',
                    text: 'Trasforma lotti di scansioni grezze in PDF puliti e ricercabili, pronti da catalogare e condividere.',
                },
                scholars: {
                    title: 'Storici e filologi',
                    text: 'Cerca nelle edizioni antiche nella lingua originale e tieni le tue note sulla pagina.',
                },
                students: {
                    title: 'Studenti e ricercatori',
                    text: 'Raccogli le fonti, evidenzia i passi ed esporta le pagine che citi.',
                },
                personal: {
                    title: 'Biblioteche personali di scansioni',
                    text: 'Pulisci libri scansionati e file DjVu a casa, offline, senza caricare nulla.',
                },
            },
        },
        faq: {
            title: 'Domande',
            items: {
                free: {
                    question: 'È gratuito?',
                    answer: 'Sì. EVB Viewer è gratuito e open source con licenza MIT, senza pubblicità, account o abbonamenti.',
                },
                files: {
                    question: 'I miei documenti vengono caricati da qualche parte?',
                    answer: 'EVB Viewer elabora i file sul tuo dispositivo. Se usi l’assistente IA, parte del contenuto del documento può essere inviata al fornitore che hai scelto.',
                },
                languages: {
                    question: "Quali lingue riconosce l'OCR?",
                    answer: 'Oltre 30, tra cui italiano, inglese, tedesco, francese, russo, greco, ebraico, arabo e siriaco. Ogni modello linguistico viene scaricato una sola volta, al primo utilizzo, e poi funziona offline.',
                },
                formats: {
                    question: 'Quali file apre?',
                    answer: 'PDF, DjVu, PNG, JPEG, TIFF, BMP, WebP e GIF. Puoi unirne diversi in un unico PDF.',
                },
                browser: {
                    question: 'Posso usarlo senza installare nulla?',
                    answer: 'Sì, su {webAppUrl}. L’app web apre PDF, file DjVu e immagini locali, esegue l’OCR nelle stesse lingue dell’app desktop e modifica, salva, unisce e ottimizza anche documenti di grandi dimensioni. La pulizia della scansione apre un nuovo PDF senza modificare il file originale.',
                },
                chromeExtension: {
                    question: 'Esiste un’estensione per Chrome?',
                    answer: 'Sì, su Chrome Web Store. Sostituisce il visualizzatore PDF integrato di Chrome e apre link PDF e DjVu direttamente in EVB Viewer con ricerca, annotazioni, modifica delle pagine, OCR e pulizia delle scansioni, mantenendo tutto localmente nel browser. Attiva «Consenti l’accesso agli URL dei file» nelle impostazioni dell’estensione di Chrome per aprire anche i file locali.',
                },
                assistant: {
                    question: "Usa l'IA?",
                    answer: 'EVB Assistant è opzionale e disattivato per impostazione predefinita. Se lo attivi, usa il tuo account Codex, Claude o Pi e può esporre un server MCP locale; pulizia delle scansioni, OCR, ricerca ed esportazione non lo usano mai.',
                },
            },
        },
        entryPoints: {
            heading: 'Quale versione scegliere?',
            description:
                'Inizia nell’app web per file locali rapidi, aggiungi l’estensione per Chrome per aprire i link PDF e DjVu direttamente in Chrome, oppure installa l’app desktop per l’integrazione nativa con il sistema operativo e i lavori più pesanti.',
            web: {
                title: 'App web',
                description:
                    'Ideale per aprire subito PDF locali, file DjVu e immagini comuni, poi rivedere, annotare ed esportare senza installare nulla.',
                point1: 'Apri PDF, file DjVu e immagini',
                point2: 'Nessuna installazione o aggiornamento manuale',
                point3: 'Ripulisci le scansioni, riconosci il testo e modifica le pagine',
            },
            chromeExtension: {
                title: 'Estensione per Chrome',
                description: 'Ideale quando apri link PDF e DjVu in Chrome e vuoi che EVB Viewer sostituisca il visualizzatore integrato.',
                point1: 'Sostituisce il visualizzatore PDF di Chrome e apre i link DjVu',
                point2: 'Esegue localmente ricerca, annotazioni, modifica delle pagine, OCR e pulizia delle scansioni',
                point3: 'Accesso opzionale ai file locali e modalità in incognito nelle impostazioni di Chrome',
            },
            desktop: {
                title: 'App desktop',
                description: 'Scegli l’app desktop per i file di grandi dimensioni o per riunire molti documenti in un unico PDF.',
                point1: 'Pulizia delle scansioni prima dell’OCR',
                point2: 'Lavori di unione ed esportazione più grandi',
                point3: 'Finestre di dialogo desktop native e integrazione con il sistema operativo',
            },
        },
        explore: {
            heading: 'Esplora il prodotto nel contesto',
            description:
                'Usa le pagine dettagliate per indicazioni sulle funzionalità browser rispetto a desktop e una guida utente pratica.',
        },
    },
    features: {
        seo: {
            title: 'Funzionalità EVB Viewer per browser e desktop',
            ogTitle: 'Panoramica delle funzionalità di EVB Viewer',
            ogDescription:
                'Ripulisci le scansioni, riconosci il testo e modifica i PDF. Confronta le funzioni del browser e dell’app desktop.',
        },
        hero: {
            badge: 'Pulizia nativa delle scansioni e OCR',
            title: 'Pulisci le scansioni grezze, poi cerca e annota il PDF',
            subtitle:
                'Raddrizza le pagine, elimina le macchie e separa le pagine affiancate. Il riconoscimento del testo supporta oltre 30 lingue sia nel browser sia nell’app desktop.',
        },
        capabilities: {
            heading: 'Capacità principali dell’area di lavoro',
            description:
                'Leggi, rivedi, annota, riorganizza ed esporta documenti in un’unica area di lavoro, poi scegli l’ambiente adatto al lavoro.',
        },
        cards: {
            pdfDjvu: {
                title: 'PDF, immagini e DjVu dove ha senso',
                description:
                    'I flussi browser aprono PDF locali, file DjVu e immagini comuni. L’app desktop evita i limiti di memoria del browser sui lavori più pesanti.',
            },
            ocr: {
                title: 'Cercare nel testo di una scansione',
                description:
                    'Il riconoscimento avviene sul tuo dispositivo. Salva il PDF per poter cercare parole nel testo anche quando lo riapri.',
            },
            annotations: {
                title: 'Strumenti di annotazione avanzati',
                description: 'Evidenzia, sottolinea, barra, disegna, inserisci note e mantieni il lavoro di revisione dentro il file.',
            },
            pages: {
                title: 'Operazioni sulle pagine',
                description:
                    'Elimina, estrai, riordina, ruota, ritaglia e cattura pagine. Le unioni nel browser sono limitate dalla memoria; il desktop è migliore per grandi lotti.',
            },
            workspace: {
                title: 'Gestione dell’area di lavoro',
                description: 'Usa schede, layout divisi, segnalibri, ricerca e pannelli laterali mirati invece di saltare tra strumenti.',
            },
            exports: {
                title: 'Più destinazioni di esportazione',
                description: 'Esporta in PDF, PNG, JPG, TIFF e DOCX dalla stessa area di lavoro che ha gestito revisione e modifiche.',
            },
        },
        workflow: {
            heading: 'Come il prodotto si inserisce nel lavoro reale',
            description:
                'Una sessione tipica di EVB Viewer inizia con lavoro rapido nel browser e passa al desktop per i lavori più impegnativi.',
            load: {
                title: 'Inizia nel browser',
                body: 'Apri subito un PDF locale, un file DjVu o un’immagine quando un’installazione rallenterebbe il compito.',
            },
            review: {
                title: 'Rivedi e annota',
                body: 'Cerca, commenta, evidenzia, confronta e riorganizza pagine senza lasciare l’area di lavoro.',
            },
            edit: {
                title: 'Usa l’app desktop per i lavori più impegnativi',
                body: 'Installa l’app desktop per l’integrazione nativa con il sistema operativo e lavori più grandi di unione/esportazione.',
            },
            export: {
                title: 'Esporta il risultato',
                body: 'Salva il risultato nel formato richiesto dal flusso di lavoro invece di ricostruire il documento altrove.',
            },
        },
        platforms: {
            heading: 'Requisiti di sistema',
            description: 'Verifica quale versione è compatibile con il tuo dispositivo e come installarla.',
            colOs: 'Piattaforma',
            colArch: 'Requisiti',
            colInstallers: 'Installazione',
            web: 'App web',
            webArch: 'Chrome o Edge 128+, Firefox 115+, Safari 17.4+',
            webInstallers: 'Nessuna installazione',
            unsupportedNote:
                'L’app desktop non funziona su Windows 7, 8 o 8.1 né sui Mac Intel. Su Windows 7, 8 e 8.1 usa l’app web in Firefox 115 ESR. Nei browser senza accesso al file system, come Firefox e Safari, il salvataggio scarica una copia.',
            chrome: 'Chrome',
            chromeExtension: 'Estensione per Chrome',
            chromeArch: 'Chrome 128+ e browser Chromium',
            chromeInstallers: 'Chrome Web Store',
            macOs: 'macOS',
            macArch: 'macOS 14 o successivo, Apple Silicon',
            macInstallers: 'DMG firmato, aggiornamenti nell’app',
            windows: 'Windows',
            winArch: 'Windows 10 (versione 1803 o successiva) o Windows 11, x64 o ARM64',
            winInstallers: 'Setup NSIS EXE, aggiornamenti nell’app',
            linux: 'Linux',
            linuxArch: 'glibc 2.35 o successivo (Ubuntu 22.04, Debian 12 o successivi), x64 o ARM64',
            android: 'Android',
            androidArch: 'Android 10 o successivo, ARM64',
            androidInstallers: 'APK firmato, aggiornamenti nell’app',
            linuxInstallers: 'DEB, aggiornamenti nell’app sulle installazioni supportate',
        },
    },
    docs: {
        seo: {
            title: 'Documentazione EVB Viewer per flussi browser e desktop',
            ogTitle: 'Guida utente EVB Viewer',
            ogDescription: 'Scopri come aprire i file, ripulire le scansioni e riconoscere il testo nel browser o nell’app desktop.',
        },
        hero: {
            title: 'Guide per l’app browser e l’app desktop',
            subtitle:
                'Inizia con l’app web per lavorare rapidamente con PDF, DjVu e immagini locali, OCR compreso, poi passa all’app desktop per l’integrazione nativa con il sistema operativo o lavori più grandi di unione/esportazione.',
        },
        guideCardAction: 'Vai alla sezione',
        browserQuickstart: {
            heading: 'Avvio rapido nel browser',
            intro: 'Usa l’app web quando il lavoro inizia con un PDF locale, un file DjVu o un’immagine comune e vuoi procedere subito.',
            li1: 'Apri un PDF, file DjVu o immagine supportata direttamente nell’area di lavoro del browser.',
            li2: 'Usa ricerca, note, evidenziazioni, riordino pagine, ritaglio, OCR ed esportazione senza installare l’app desktop. Lascia i lotti di unione molto grandi al desktop.',
            li3: 'I flussi browser sono ideali per file più leggeri, cicli di revisione rapidi e lotti di unione limitati.',
            li4: 'L’OCR nel browser legge le stesse lingue dell’app desktop. Puoi pulire le scansioni nel browser prima di eseguire l’OCR.',
        },
        chromeExtension: {
            heading: 'Estensione per Chrome',
            intro: 'Installa EVB Viewer da Chrome Web Store per sostituire il visualizzatore PDF integrato di Chrome e aprire i link PDF e DjVu direttamente nell’area di lavoro di EVB Viewer.',
            li1: 'Apre i link web a file PDF e DjVu in EVB Viewer mantenendo l’indirizzo del documento nella barra URL di Chrome.',
            li2: 'Esegue localmente ricerca, annotazioni, modifica delle pagine, OCR, pulizia delle scansioni e conversione da DjVu a PDF nello spazio di archiviazione dell’estensione.',
            li3: 'Usa «Apri in Chrome» durante il caricamento per restituire la scheda a Chrome, oppure salva una copia nella cartella Download dalla barra di stato.',
            li4: 'Per aprire file locali dal disco, apri {extensionsUrl}, accedi ai dettagli di EVB Viewer e attiva {allowFileUrls}. Attiva {allowIncognito} per usarla nelle finestre di navigazione in incognito.',
            allowFileUrlsLabel: 'Consenti l’accesso agli URL dei file',
            allowIncognitoLabel: 'Consenti modalità Incognito',
            action: 'Installa dal Chrome Web Store',
        },
        bookmarks: {
            title: 'In questa pagina',
            browserQuickstart: 'Avvio rapido nel browser',
            chromeExtension: 'Estensione per Chrome',
            workspaceOverview: 'Panoramica area di lavoro',
            unsignedInstallation: 'Installazione',
            openAndCombine: 'Aprire e combinare file',
            tabsAndSplits: 'Schede ed editor diviso',
            pagesPanel: 'Pannello pagine e ordinamento',
            annotationsNotes: 'Annotazioni e note',
            ocrExport: 'OCR ed esportazioni',
            menusShortcuts: 'Menu e scorciatoie',
            accessibility: 'Screen reader e accesso da tastiera',
            license: 'Licenza',
        },
        workspace: {
            heading: 'Panoramica area di lavoro',
            intro: 'Sia nel browser sia nell’app desktop puoi aprire file PDF, DjVu e immagini, ripulire le scansioni e riconoscere il testo.',
            li1: 'In alto: barra schede per aprire, riordinare, dividere e spostare schede.',
            li2: 'Sotto le schede: barra strumenti per salvataggio, stampa, annulla/ripeti, zoom, modalità selezione/mano, annotazioni, Scansione e OCR, Trova, Altri strumenti e Impostazioni.',
            li3: 'Al centro: visualizzatore documenti con layout a pagina singola o pagine affiancate. Su desktop, Vista → Nascondi i margini nasconde i margini bianchi ampi mentre leggi senza modificare il file.',
            li4: 'Barra laterale sinistra: pannelli annotazioni, pagine, segnalibri e ricerca. Su desktop, i PDF con file allegati mostrano anche Allegati, dove puoi salvare un file o scegliere Salva tutto… in una cartella.',
            bookmarksDrag:
                'Trascina la maniglia a sei punti per riordinare o annidare i segnalibri. Nel browser, attiva prima Modifica segnalibri.',
            li5: 'Barra di stato inferiore: percorso file, dimensione file, zoom, stato salvataggio e «Mostra nella cartella».',
        },
        unsigned: {
            heading: 'Installare build desktop',
            intro: 'Scarica la versione per il tuo computer dal sito di EVB Viewer o dalla pagina ufficiale delle versioni su GitHub.',
            li1: 'Installa sempre file pubblicati nelle release di {repo}.',
            li2: 'Windows SmartScreen può mostrare un avviso per il programma di installazione EXE autonomo; segui i passaggi per Windows qui sotto se richiesto.',
            macosHeading: 'macOS (DMG):',
            macosLi1: 'Apri il DMG e trascina EVB Viewer in Applicazioni.',
            macosLi2:
                'Le build macOS sono firmate con Developer ID e notarizzate da Apple. Avvia EVB Viewer da Applicazioni. Se non puoi aggiornare quella copia, chiedi a un amministratore o installa una copia nella cartella Applicazioni dentro la tua cartella utente.',
            windowsHeading: 'Windows (EXE):',
            windowsLi1: 'Esegui l’installer EXE da Download.',
            windowsLi2: 'Se appare SmartScreen, fai clic su {moreInfo}, poi su {runAnyway}.',
            windowsLi3:
                'Completa la configurazione, poi avvia EVB Viewer dal menu Start o dal collegamento sul desktop. I futuri aggiornamenti si installano nell’app.',
            androidHeading: 'Installazione su Android',
            androidSource:
                'Scarica l’APK firmato dalla pagina dei download di EVB Viewer. L’app non viene distribuita tramite Google Play.',
            androidVerify:
                'Usa AppVerifier o esegui {command} e confronta l’impronta SHA-256 del certificato di firma con quella sulla pagina dei download.',
            androidInstall:
                'Consenti al browser di installare app sconosciute, apri l’APK e tocca Installa. Poi puoi revocare l’autorizzazione.',
            androidUpdates: 'Riceverai i prossimi aggiornamenti nell’app.',
            androidOcr: 'I modelli OCR vengono scaricati al primo utilizzo di ogni lingua.',
            linuxHeading: 'Linux (DEB):',
            linuxLi1:
                'Salva il lavoro e chiudi EVB Viewer e qualsiasi assistente che lo sta usando prima di installare. Installa il DEB con il gestore pacchetti o con un doppio clic nel centro software.',
            linuxLi2: 'Nella cartella dei download, esegui {command} con il nome del file .deb scaricato.',
            linuxLi3:
                'Dopo l’installazione, avvia EVB Viewer dal launcher delle applicazioni del desktop. Le installazioni DEB supportate con polkit e systemd ricevono gli aggiornamenti nell’app; altrimenti l’app offre un download manuale.',
        },
        commands: {
            openFile: 'File → Apri file...',
            openRecent: 'Apri recenti',
            convertToPdf: 'Converti in PDF...',
            exportDocx: 'Esporta documento Word…',
            exportImages: 'Esporta immagini',
            exportMultiPageTiff: 'Esporta TIFF multipagina',
            captureRegion: 'Cattura area',
        },
        openCombine: {
            heading: 'Aprire e combinare file',
            intro: 'Usa {menuPath} per aprire file supportati. I flussi browser coprono PDF, file DjVu e immagini comuni; il desktop è migliore per la pulizia delle scansioni e lavori di unione più grandi.',
            li1: 'I tipi di file supportati includono PDF, DjVu, PNG, JPG/JPEG, TIFF, BMP, WEBP e GIF.',
            li2: 'Puoi selezionare più PDF, file DjVu o immagini insieme. L’unione nel browser è limitata dalla memoria; usa il desktop per lotti più grandi.',
            li3: 'Su desktop, un singolo file mantiene il proprio nome con .pdf e un PDF combinato si apre non salvato; Salva con nome propone un nome come {example} accanto al primo file selezionato.',
            li4: 'Su desktop, l’elenco di combinazione mostra quante pagine ha ogni file, conserva l’elenco quando guardi un’altra pagina e continua in background mentre leggi. Il PDF combinato si apre in una nuova scheda così il lavoro corrente resta intatto.',
            li5: '{openRecent} conserva la cronologia e include un comando per cancellare i file recenti. Su desktop, i libri si riaprono da dove li avevi lasciati; disattiva «Riapri i documenti da dove li avevo lasciati» in Impostazioni se preferisci la prima pagina.',
            convertIntro: 'Apri un file DjVu. Fai clic su {menuPath} sopra la prima pagina e scegli le opzioni di conversione.',
        },
        tabsSplits: {
            heading: 'Schede ed editor diviso',
            intro: 'Le schede supportano riordino tramite trascinamento, chiusura con clic centrale, indicatori di modifiche non salvate e azioni contestuali.',
            li1: 'Fai clic destro sulla scheda del PDF → Dividi a destra. Entrambi i riquadri mostrano lo stesso file.',
            li2: 'Scorri nel riquadro di destra. La pagina a sinistra resta ferma.',
            li3: 'I pannelli divisi includono un divisore trascinabile per riequilibrare lo spazio del layout.',
            li4: 'Chiudi la scheda di destra con ×. La scheda originale resta aperta.',
        },
        pagesPanel: {
            heading: 'Pannello pagine e ordinamento',
            li1: 'Fai clic su una miniatura per passare a una pagina.',
            li2: 'Usa {shift} + clic per selezione intervallo e {cmdCtrl} + clic per attivare/disattivare la selezione multipla.',
            li3: 'La barra strumenti di selezione supporta rotazione, estrazione in nuovo PDF, esportazione pagine, eliminazione e deselezione rapida.',
            li4: 'Fai clic destro sulle miniature selezionate per azioni contestuali pagina: inserisci prima/dopo, seleziona tutto, inverti selezione.',
            li5: 'Trascina le miniature per riordinare le pagine.',
            li6: 'Rilascia file esterni tra le miniature per inserire pagine direttamente nel documento.',
            li7: 'Su desktop, Pagine → Dividi le pagine in due divide le doppie pagine scansionate in due pagine nel PDF aperto, e Pagine → Unisci due pagine in una affianca coppie di pagine in un nuovo PDF.',
        },
        annotations: {
            heading: 'Annotazioni e note',
            intro: 'Il pannello annotazioni offre strumenti di creazione, controlli di stile e gestione note.',
            li1: 'Gli strumenti includono testo libero, disegno a mano libera, nota adesiva, evidenziatore, sottolineato, linea ondulata, barrato, rettangolo, cerchio, linea e freccia. La modalità tavoletta grafica mantiene gli strumenti attivi con spessore fisso (senza sensibilità alla pressione della penna).',
            li2: 'L’editor stile controlla colore dello strumento, tratto/riempimento, spessore e dimensione testo quando pertinente.',
            li3: 'Le note adesive possono essere create da testo selezionato o posizionate in qualsiasi punto di una pagina.',
            li4: 'L’elenco note supporta filtro, focus rapido, copia testo e azioni di eliminazione.',
            li5: 'Su desktop, una nota aperta sta accanto alla pagina, cresce mentre scrivi e scorre con la sua pagina; Elimina nota si trova nel menu della nota e può essere annullato. Nel browser, un doppio clic apre una finestra pop-up.',
        },
        ocrExport: {
            heading: 'OCR ed esportazioni',
            intro: 'Ripulisci le scansioni prima di avviare il riconoscimento del testo. Puoi fare entrambe le cose nel browser, nell’estensione per Chrome o nell’app desktop.',
            li1: 'Il popup OCR supporta modalità tutte le pagine, pagina corrente o intervallo personalizzato.',
            li2: 'Cerca le lingue per nome o codice; il selettore le raggruppa in Selezionate, Installate e Disponibili per il download.',
            li3: 'Puoi fermare l’OCR in corso e seguire l’avanzamento pagina per pagina. Su desktop, fermare il riconoscimento del testo conserva le pagine già completate.',
            li4: 'Dopo il completamento dell’OCR, il documento è ricercabile e pronto per l’esportazione testo.',
            li5: '{command} è disponibile dal menu File, da Altri strumenti, da Rivedi testo e dalla finestra OCR al termine del riconoscimento.',
            li6: '{exportImages} e {exportTiff} offrono selezione dell’ambito pagine (tutte/corrente/intervallo/selezionate).',
            li7: '{captureRegion} copia una regione selezionata negli appunti; premi {esc} per annullare la modalità cattura.',
        },
        menusShortcuts: {
            heading: 'Menu e scorciatoie',
            menuCol: 'Menu',
            menuActionsCol: 'Cosa controlla',
            actionCol: 'Azione',
            shortcutCol: 'Scorciatoia',
            menuFile: 'File',
            menuFileActions:
                'Apri file, Apri recenti, Combina file in PDF, Salva, Salva con nome, Stampa, Esporta PDF… (desktop), Esporta documento Word/Immagini/TIFF, manutenzione PDF, Nuova scheda, Riapri scheda chiusa, Chiudi scheda',
            menuActions: 'Modifica',
            menuActionsActions:
                'Annulla, Ripeti, Taglia, Copia, Copia come paragrafi, Incolla, Seleziona tutto, Trova / Trova successivo / Trova precedente',
            menuPages: 'Pagine',
            menuPagesActions:
                'Elimina, estrai, ruota, inserisci, Inserisci pagina vuota, Dividi le pagine in due e Unisci due pagine in una (desktop), ritaglia, uniforma le dimensioni delle pagine e numera le pagine',
            menuView: 'Vista',
            menuViewActions:
                'Zoom, layout di pagina, Nascondi i margini (desktop), Pagine da destra a sinistra (desktop), ruota vista, navigazione pagine, Mano/Selezione testo, Cattura area, Barra laterale, Schermo intero, dividi e ingrandisci riquadri, Modalità tavoletta grafica, Nuova lavagna',
            menuAnnotate: 'Annota',
            menuAnnotateActions:
                'Pannello Annotazioni (evidenzia, sottolinea, barra, linea ondulata, testo, disegna, forme), Aggiungi nota, Inserisci immagine da file, Incolla immagine dagli appunti',
            menuScanOcr: 'Scansione e OCR',
            menuScanOcrActions: 'Pulisci scansione, Riconosci testo (OCR), Rivedi testo',
            menuWindow: 'Finestra',
            menuWindowActions: 'Spostare una scheda in una finestra nuova o esistente oppure unire più finestre',
            menuHelp: 'Aiuto',
            menuHelpActions:
                'Guida utente, Scorciatoie da tastiera, Segnala un problema, Risoluzione dei problemi (Gestione attività e log), Ringraziamenti e Controlla aggiornamenti / Informazioni su EVB Viewer (Windows/Linux)',
            shortcutOpenFile: 'Apri file',
            shortcutSave: 'Salva',
            shortcutSaveAs: 'Salva con nome',
            shortcutExportDocx: 'Esporta documento Word',
            shortcutNewTab: 'Nuova scheda',
            shortcutCloseTab: 'Chiudi scheda',
            shortcutUndo: 'Annulla',
            shortcutRedo: 'Ripeti',
            shortcutZoomIn: 'Aumenta zoom',
            shortcutZoomOut: 'Riduci zoom',
            shortcutActualSize: 'Dimensione reale',
            shortcutFitWidth: 'Adatta alla larghezza',
            shortcutFitHeight: 'Adatta all’altezza',
            shortcutSplitEditor: 'Nuovo pannello a destra',
            shortcutFind: 'Trova nel documento',
            shortcutCycleTabs: 'Scorri schede',
            contextMenuNote:
                'La maggior parte dei controlli di modifica e layout è disponibile sia dai menu sia dai menu contestuali di scheda/pagina. Su desktop, Esc esegue una sola azione per pressione: chiude un menu, una finestra di dialogo o una nota aperta, annulla uno strumento o una selezione, oppure esce dallo schermo intero.',
            repoNote: 'Per bug e richieste di funzionalità, consulta il repository del progetto.',
        },
        accessibility: {
            heading: 'Screen reader e accesso da tastiera',
            intro: 'L’app desktop espone menu, barra degli strumenti, barra laterale, Impostazioni, finestre di dialogo e pagine PDF visibili agli screen reader di sistema (VoiceOver su macOS, Assistente vocale e NVDA su Windows, Orca su Linux).',
            li1: 'I PDF con tag espongono titoli, link, figure con testo alternativo e blocchi di testo; i PDF senza tag espongono il testo in ordine di lettura, e le annotazioni della pagina sono esposte dopo il testo della pagina oltre che nel pannello Annotazioni.',
            li2: 'Puoi selezionare il testo disponibile tramite uno screen reader. Le scansioni che contengono solo immagini richiedono prima l’OCR. In Pulizia delle scansioni, porta il focus su una maniglia e usa i tasti freccia. Tieni premuto Maiusc per spostarla di più.',
            li3: 'I controlli automatici dell’albero di accessibilità sono superati; i test vocali dal vivo su VoiceOver, Assistente vocale, NVDA e Orca sono ancora in corso.',
        },
        license: {
            heading: 'Licenza',
            text: 'MIT. Copyright © 2026 Eugene Barsky.',
        },
    },
} as const;
