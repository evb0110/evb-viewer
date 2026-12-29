export default {
    app: {
        title: 'EVB Viewer',
        description:
            'Offline-Werkzeuge zum Bereinigen roher Scans und von DjVu-Dateien, für OCR, Annotationen und PDF-Export im Browser und auf macOS, Windows, Linux und Android. Kostenlos und unter der MIT-Lizenz.',
        seo: { titleTemplate: '{title} · EVB Viewer' },
    },
    header: {
        nav: {
            home: 'Startseite',
            features: 'Funktionen',
            docs: 'Dokumentation',
        },
        github: 'GitHub',
    },
    colorMode: {
        switchToDark: 'Zum dunklen Modus wechseln',
        switchToLight: 'Zum hellen Modus wechseln',
    },
    footer: {
        copyright: 'Copyright © 2026 {author}',
        author: 'Eugene Barsky',
        docs: 'Dokumentation',
        features: 'Funktionen',
        viewSource: 'Quellcode anzeigen',
        privacy: 'Datenschutz',
        license: 'MIT-Lizenz',
        linksLabel: 'Website-Links',
        sentryAcknowledgement: {
            message: 'Vielen Dank an Sentry für die Unterstützung von EVB Viewer durch sein Open-Source-Programm.',
            linkLabel: 'Mehr über Sentry für Open Source erfahren',
        },
    },
    tutorials: {
        computer: 'Computer',
        phone: 'Smartphone-Browser',
        android: 'Android-App',
        mac: 'Mac-App',
        browser: 'Browser',
        written: 'Textanleitung',
        silent: 'Video ohne Ton',
        english: 'Das Video zeigt die englische Oberfläche.',
        progress: 'Schritt {current} von {count}',
        steps: 'Anleitung',
        enlarged: 'Vergrößerter Ausschnitt',
        previous: 'Vorheriger Schritt',
        next: 'Nächster Schritt',
        replay: 'Schritt wiederholen',
        speed: 'Geschwindigkeit',
        expand: 'Anleitung vergrößern',
        collapse: 'Anleitung verkleinern',
        unavailable: 'Für diese Ansicht gibt es noch keine Anleitung. Bitte eine andere wählen.',
        failed: 'Video nicht verfügbar. Folge der Anleitung unten.',
        related: 'Passende Anleitung',
        layout: 'Ansicht',
        original: 'Im Video',
        wide: 'Bei breiter Symbolleiste auf die Schere klicken.',
        title: 'Anleitungen',
        overview: 'Kurze Videos und Schritt-für-Schritt-Anleitungen für EVB Viewer.',
        copy: 'Link kopieren',
        copied: 'Link kopiert',
        manualCopy: 'Kopieren Sie diesen Link manuell:',
        search: 'Anleitung suchen',
        empty: 'Keine Treffer. Versuchen Sie ein anderes Wort.',
        reset: 'Alle Anleitungen anzeigen',
        pages: 'Seiten ordnen',
        reading: 'Lesen und navigieren',
        scans: 'Scans bereinigen und Text erkennen',
        share: 'Kommentieren und teilen',
        files: 'Dateien umwandeln und reparieren',
        extractPages: {
            aliases: 'pdf teilen aufteilen zerlegen einzelne seiten speichern',
            title: 'PDF-Seiten auswählen und extrahieren',
            description: 'Speichern Sie nur die gewünschten Seiten als eigene PDF-Datei. Im Video sind es die Seiten 2, 3 und 5.',
            open: 'Den Tab „Seiten“ öffnen',
            openText:
                'Öffnen Sie die PDF-Datei und wählen Sie „Seiten“ in der Seitenleiste. Auf dem Smartphone finden Sie die Taste für die Seitenleiste neben dem Menü.',
            select: 'Seiten markieren',
            selectText:
                'Bewegen Sie den Mauszeiger über die Miniaturansicht und setzen Sie oben links ein Häkchen. Auf dem Smartphone ist das Kästchen sofort sichtbar. Ein Klick auf das Vorschaubild selbst führt nur zur Seite.',
            extract: 'In neue PDF extrahieren',
            extractText:
                'Wählen Sie unten in der Seitenleiste das Blattsymbol mit dem Pfeil nach unten. Speichern Sie die Datei auf Nachfrage unter einem neuen Namen oder sehen Sie im Downloadordner nach.',
        },
    },
    home: {
        seo: {
            title: 'EVB Viewer Web-App und Desktop-Downloads',
            description:
                'EVB Viewer im Web nutzen oder für Android, macOS, Windows oder Linux herunterladen. Scans öffnen, Text erkennen und durchsuchbare PDFs speichern.',
            ogTitle: 'EVB Viewer für Dokumentarbeit im Web und auf dem Desktop',
        },
        hero: {
            lede: 'EVB Viewer bereinigt rohe Scans und DjVu-Dateien, erkennt ihren Text und speichert durchsuchbare, annotierbare PDFs. Es läuft offline unter macOS, Windows und Linux, ist kostenlos und MIT-lizenziert.',
            title: 'Rohe Scans in durchsuchbare PDFs verwandeln',
            iosWebApp: 'Auf dem iPhone oder iPad die Web-App verwenden.',
            legacyWindowsWebApp: 'Unter Windows 7, 8 oder 8.1 die Web-App in Firefox 115 ESR verwenden.',
            downloadFor: 'Für {platform} herunterladen',
            downloadForArch: 'Für {platform} ({arch}) herunterladen',
            downloadInstaller: '{installerLabel} herunterladen',
            browseInstallers: 'Alle Installer anzeigen',
            chromeExtension: 'Chrome-Erweiterung',
            openInBrowser: 'Im Browser verwenden',
            detectionUnavailable:
                'Die automatische Installer-Erkennung ist nicht verfügbar. Du kannst weiterhin die Web-App öffnen oder unten einen Desktop-Build auswählen.',
            suggestedDevice: 'Empfohlener Desktop-Build: {installerLabel}',
            published: 'Veröffentlicht am {date}',
        },
        film: {
            ariaLabel: 'EVB Viewer findet nach der Texterkennung zwei Treffer für „Edessa“ im Buch von 1880.',
            play: 'Aufnahme abspielen',
            pause: 'Aufnahme anhalten',
            position: 'Position in der Aufnahme',
            caption: 'Wir bereinigen den Scan eines Buchs von 1880, lassen den deutschen Text erkennen und suchen nach „Edessa“.',
        },
        installers: {
            heading: 'Downloads',
            description: 'Wähle die passende Version für dein Gerät. Auch im Browser kannst du Scans bereinigen und Text erkennen.',
            loading: 'Links zur neuesten Version werden geladen...',
            error: 'Release-Artefakte konnten im Moment nicht geladen werden.',
            retry: 'Erneut versuchen',
            selectLabel: 'Installer auswählen',
            details: '{name} · {size}',
            downloadSelected: 'Ausgewählten Installer herunterladen',
            stableRelease: 'Stabile Version auf GitHub',
            nightly: {
                title: 'Nightly-Downloads',
                hint: 'Testversionen können Fehler enthalten. Für den täglichen Gebrauch empfehlen wir den regulären Download oben.',
                androidHint:
                    'Unter Android lässt sich die stabile Version erst wieder installieren, wenn sie neuer ist als die installierte Nightly-Version.',
                all: 'Alle Nightly-Downloads und Versionshinweise auf GitHub',
            },
            noArtifacts: 'In der neuesten Version wurden keine Installer-Artefakte gefunden.',
            recommended: 'Empfohlen',
            mirror: 'Spiegel',
            store: {
                title: 'Microsoft Store',
                detail: 'Von Microsoft signierte Windows-App',
                meta: 'Automatische Updates über den Store',
                ariaLabel: 'EVB Viewer aus dem Microsoft Store herunterladen',
            },
            chromeStore: {
                title: 'Chrome Web Store',
                detail: 'PDF- und DjVu-Viewer für Chrome',
                meta: 'Automatische Updates über den Web Store',
                ariaLabel: 'EVB Viewer aus dem Chrome Web Store herunterladen',
            },
            packageSize: '{package} · {size}',
            android: {
                verify: 'APK installieren und prüfen',
                certificate: 'Signaturzertifikat (SHA-256)',
                copy: 'Kopieren',
                copied: 'Kopiert',
            },
            platformHint: {
                android: 'Für ARM64-Smartphones und -Tablets ab Android 10.',
                macos: 'Für Macs mit Apple Silicon (Chips der M-Serie) ab macOS 14.',
                windows:
                    'Für Windows 10 (Version 1803 oder neuer) und Windows 11. Die meisten Windows-PCs nutzen Intel/AMD 64-bit; wähle ARM64 für Snapdragon- oder ARM-Geräte.',
                linux: 'DEB-Pakete für Ubuntu ab 22.04, Debian ab 12 und davon abgeleitete Distributionen.',
                chrome: 'Ersetzt den PDF-Viewer von Chrome und öffnet DjVu-Links direkt in Chrome 128+ und Chromium-Browsern.',
                default: 'Wähle den Build, der zu deinem Betriebssystem und Prozessor passt.',
            },
            arch: {
                appleSilicon: 'Apple Silicon',
                x64: 'Intel / AMD 64-bit',
                arm64: 'ARM64',
                universal: 'Universal',
            },
            package: {
                deb: 'DEB-Paket',
                dmg: 'DMG-Installer',
                exe: 'EXE-Installer',
            },
            detail: {
                androidArm64: 'Ab Android 10 · ARM64',
                linuxDeb: 'Ubuntu/Debian-Paket',
                macosArm64: 'Für Macs der M-Serie',
                windowsArm64: 'Für Snapdragon- und ARM-PCs',
                windowsX64: 'Für die meisten Intel/AMD-PCs',
            },
        },
        features: {
            title: 'Was es kann',
            items: {
                cleanup: {
                    title: 'Scan-Bereinigung',
                    text: 'Geraderichten, Entflecken, Binarisieren, Zuschneiden und Teilen von Doppelseiten mit einer nativen Engine, mit Vorher-nachher-Vergleich für jede Seite.',
                },
                ocr: {
                    title: 'Texterkennung in über 30 Sprachen',
                    text: 'Mit der Texterkennung (OCR) kannst du Wörter in gescannten Seiten suchen und Text kopieren.',
                },
                search: {
                    title: 'Suchen und navigieren',
                    text: 'Durchsuche den erkannten Text auf allen Seiten, springe zwischen Treffern und bewege dich mit Miniaturen, Lesezeichen, Tabs und geteilten Ansichten.',
                },
                annotate: {
                    title: 'Anmerkungen in der Datei',
                    text: 'Markieren, unterstreichen, durchstreichen, zeichnen und Notizen hinzufügen. Die Anmerkungen werden im PDF selbst gespeichert.',
                },
                pages: {
                    title: 'Seiten bearbeiten',
                    text: 'Seiten löschen, extrahieren, umsortieren, drehen und zuschneiden oder PDFs, DjVu-Dateien und Bilder zu einem PDF zusammenführen.',
                },
                export: {
                    title: 'Export',
                    text: 'Speichere das Dokument als PDF, einzelne Seiten als PNG, JPG oder TIFF oder den Text als DOCX.',
                },
            },
        },
        audience: {
            title: 'Für wen',
            items: {
                archives: {
                    title: 'Archive und Bibliotheken',
                    text: 'Mach aus Stapeln roher Scans saubere, durchsuchbare PDFs, bereit zum Katalogisieren und Teilen.',
                },
                scholars: {
                    title: 'Historiker und Philologen',
                    text: 'Durchsuche alte Ausgaben in ihrer Originalsprache und behalte deine Notizen auf der Seite.',
                },
                students: {
                    title: 'Studierende und Forschende',
                    text: 'Sammle Quellen, markiere Passagen und exportiere die Seiten, die du zitierst.',
                },
                personal: {
                    title: 'Private Scanbibliotheken',
                    text: 'Bereinige gescannte Bücher und DjVu-Dateien zu Hause, offline, ohne etwas hochzuladen.',
                },
            },
        },
        faq: {
            title: 'Fragen',
            items: {
                free: {
                    question: 'Ist es kostenlos?',
                    answer: 'Ja. EVB Viewer ist kostenlos und quelloffen unter der MIT-Lizenz, ohne Werbung, Konten oder Abonnements.',
                },
                files: {
                    question: 'Werden meine Dokumente irgendwohin hochgeladen?',
                    answer: 'EVB Viewer verarbeitet deine Dateien auf deinem Gerät. Wenn du den optionalen KI-Assistenten nutzt, kann er Inhalte des Dokuments an den von dir gewählten Anbieter senden.',
                },
                languages: {
                    question: 'Welche Sprachen erkennt die OCR?',
                    answer: 'Über 30, darunter Deutsch, Englisch, Französisch, Russisch, Griechisch, Hebräisch, Arabisch und Syrisch. Jedes Sprachmodell wird beim ersten Einsatz einmal heruntergeladen und funktioniert danach offline.',
                },
                formats: {
                    question: 'Welche Dateien öffnet es?',
                    answer: 'PDF, DjVu, PNG, JPEG, TIFF, BMP, WebP und GIF. Mehrere davon lassen sich zu einem PDF zusammenführen.',
                },
                browser: {
                    question: 'Kann ich es ohne Installation nutzen?',
                    answer: 'Ja, unter {webAppUrl}. Die Browser-App öffnet lokale PDFs, DjVu-Dateien und Bilder, führt OCR in denselben Sprachen wie die Desktop-App aus und bearbeitet, speichert, kombiniert und optimiert auch große Dokumente. Die Scanbereinigung öffnet eine neue PDF-Datei und lässt das Original unverändert.',
                },
                chromeExtension: {
                    question: 'Gibt es eine Chrome-Erweiterung?',
                    answer: 'Ja, im Chrome Web Store. Sie ersetzt den integrierten PDF-Viewer von Chrome und öffnet PDF- und DjVu-Links direkt in EVB Viewer mit Suche, Anmerkungen, Seitenbearbeitung, OCR und Scan-Bereinigung, wobei alles lokal im Browser bleibt. Aktiviere „Zugriff auf Datei-URLs zulassen“ in den Erweiterungseinstellungen von Chrome, um auch lokale Dateien zu öffnen.',
                },
                assistant: {
                    question: 'Nutzt es KI?',
                    answer: 'EVB Assistant ist optional und standardmäßig deaktiviert. Wenn du ihn aktivierst, verwendet er dein eigenes Codex-, Claude- oder Pi-Konto und kann einen lokalen MCP-Server bereitstellen; Scan-Bereinigung, OCR, Suche und Export verwenden ihn nie.',
                },
            },
        },
        entryPoints: {
            heading: 'Welche Version passt zu dir?',
            description:
                'Starte in der Web-App für schnelle lokale Dateien, füge die Chrome-Erweiterung hinzu, um PDF- und DjVu-Links direkt in Chrome zu öffnen, oder installiere die Desktop-App für native Betriebssystemintegration und umfangreichere Aufgaben.',
            web: {
                title: 'Web-App',
                description:
                    'Am besten, um lokale PDFs, DjVu-Dateien und gängige Bilder sofort zu öffnen und anschließend ohne Installation zu prüfen, zu markieren und zu exportieren.',
                point1: 'PDFs, DjVu-Dateien und Bilder öffnen',
                point2: 'Keine Installation oder manuellen Updates nötig',
                point3: 'Scans bereinigen, Text erkennen und Seiten bearbeiten',
                action: 'Web-App öffnen',
            },
            chromeExtension: {
                title: 'Chrome-Erweiterung',
                description:
                    'Ideal, wenn du PDF- und DjVu-Links in Chrome öffnest und den integrierten Viewer durch EVB Viewer ersetzen möchtest.',
                point1: 'Ersetzt den PDF-Viewer von Chrome und öffnet DjVu-Links',
                point2: 'Führt Suche, Anmerkungen, Seitenbearbeitung, OCR und Scan-Bereinigung lokal aus',
                point3: 'Optionaler Zugriff auf lokale Dateien und Inkognito-Modus in den Chrome-Einstellungen',
                action: 'Aus dem Chrome Web Store installieren',
            },
            desktop: {
                title: 'Desktop-App',
                description:
                    'Die Desktop-App eignet sich besonders für umfangreiche Dateien, etwa wenn du viele Dokumente zu einer PDF zusammenfügen möchtest.',
                point1: 'Scan-Bereinigung vor der OCR',
                point2: 'Größere Zusammenführungs- und Exportaufgaben',
                point3: 'Native Desktop-Dialoge und Betriebssystemintegration',
                action: 'Desktop-Builds anzeigen',
            },
        },
        explore: {
            heading: 'Produkt im Kontext erkunden',
            description:
                'Nutze die Detailseiten für Hinweise zu Browser- gegenüber Desktop-Funktionen und eine praktische Benutzeranleitung.',
            featuresPage: 'Vollständige Funktionsseite öffnen',
            docsPage: 'Vollständige Dokumentation öffnen',
        },
    },
    features: {
        seo: {
            title: 'EVB Viewer Funktionen für Browser und Desktop',
            ogTitle: 'EVB Viewer Funktionsübersicht',
            ogDescription:
                'Scans bereinigen, Text erkennen und PDFs bearbeiten: Vergleiche die Funktionen im Browser und in der Desktop-App.',
        },
        hero: {
            badge: 'Native Scan-Bereinigung und OCR',
            title: 'Rohe Scans bereinigen, dann das PDF durchsuchen und annotieren',
            subtitle:
                'Richte schiefe Seiten gerade, entferne Flecken und trenne Doppelseiten. Die Texterkennung unterstützt über 30 Sprachen, im Browser ebenso wie in der Desktop-App.',
        },
        capabilities: {
            heading: 'Kernfunktionen des Arbeitsbereichs',
            description:
                'Lies, prüfe, kommentiere, ordne neu und exportiere Dokumente in einem Arbeitsbereich, und wähle dann die Laufzeit, die zur Aufgabe passt.',
        },
        cards: {
            pdfDjvu: {
                title: 'PDF, Bilder und DjVu dort, wo es passt',
                description:
                    'Browser-Workflows öffnen lokale PDFs, DjVu-Dateien und gängige Bilder. Die Desktop-App vermeidet Browser-Speichergrenzen bei umfangreicheren Aufgaben.',
            },
            ocr: {
                title: 'In Scans suchen',
                description:
                    'Die Texterkennung läuft auf deinem Gerät. Wenn du die PDF danach speicherst, kannst du auch beim nächsten Öffnen im Text suchen.',
            },
            annotations: {
                title: 'Umfangreiche Annotationswerkzeuge',
                description:
                    'Markieren, unterstreichen, durchstreichen, zeichnen, Notizen platzieren und Prüfungsarbeit in der Datei behalten.',
            },
            pages: {
                title: 'Seitenoperationen',
                description:
                    'Lösche, extrahiere, sortiere, drehe, beschneide und erfasse Seiten. Browser-Zusammenführungen sind speicherbegrenzt; Desktop eignet sich besser für große Stapel.',
            },
            workspace: {
                title: 'Arbeitsbereichsverwaltung',
                description:
                    'Nutze Tabs, geteilte Layouts, Lesezeichen, Suche und fokussierte Seitenbereiche, statt zwischen Werkzeugen zu springen.',
            },
            exports: {
                title: 'Mehrere Exportziele',
                description:
                    'Exportiere nach PDF, PNG, JPG, TIFF und DOCX aus demselben Arbeitsbereich, der Prüfung und Bearbeitung erledigt hat.',
            },
        },
        workflow: {
            heading: 'Wie das Produkt in echte Arbeit passt',
            description:
                'Eine typische EVB-Viewer-Sitzung beginnt mit schneller Arbeit im Browser und wechselt zum Desktop, wenn der Umfang es erfordert.',
            load: {
                title: 'Im Browser starten',
                body: 'Öffne ein lokales PDF, eine DjVu-Datei oder ein Bild sofort, wenn eine Installation die Aufgabe bremsen würde.',
            },
            review: {
                title: 'Prüfen und kommentieren',
                body: 'Suche, kommentiere, markiere, vergleiche und ordne Seiten neu, ohne den Arbeitsbereich zu verlassen.',
            },
            edit: {
                title: 'Für größere Aufgaben zum Desktop wechseln',
                body: 'Installiere die Desktop-App für native Betriebssystemintegration und größere Zusammenführungs- oder Exportaufgaben.',
            },
            export: {
                title: 'Ergebnis exportieren',
                body: 'Speichere das Ergebnis im Format, das der Arbeitsablauf braucht, statt das Dokument anderswo neu aufzubauen.',
            },
        },
        platforms: {
            heading: 'Systemvoraussetzungen',
            description: 'Hier siehst du, welche Version auf deinem Gerät läuft und wie du sie installierst.',
            colOs: 'Plattform',
            colArch: 'Voraussetzungen',
            colInstallers: 'Installation',
            web: 'Web-App',
            webArch: 'Chrome oder Edge 128+, Firefox 115+, Safari 17.4+',
            webInstallers: 'Keine Installation',
            unsupportedNote:
                'Die Desktop-App läuft nicht unter Windows 7, 8 oder 8.1 und nicht auf Intel-Macs. Unter Windows 7, 8 und 8.1 die Web-App in Firefox 115 ESR verwenden. In Browsern ohne Dateisystemzugriff, etwa Firefox und Safari, lädt Speichern eine Kopie herunter.',
            chrome: 'Chrome',
            chromeExtension: 'Chrome-Erweiterung',
            chromeArch: 'Chrome 128+ und Chromium-Browser',
            chromeInstallers: 'Chrome Web Store',
            macOs: 'macOS',
            macArch: 'macOS 14 oder neuer, Apple Silicon',
            macInstallers: 'Signiertes DMG, Updates in der App',
            windows: 'Windows',
            winArch: 'Windows 10 (Version 1803 oder neuer) oder Windows 11, x64 oder ARM64',
            winInstallers: 'NSIS-Setup-EXE, Updates in der App',
            linux: 'Linux',
            linuxArch: 'glibc 2.35 oder neuer (Ubuntu 22.04, Debian 12 oder neuer), x64 oder ARM64',
            android: 'Android',
            androidArch: 'Android 10 oder neuer, ARM64',
            androidInstallers: 'Signierte APK, Updates in der App',
            linuxInstallers: 'DEB, Updates in der App bei unterstützten Installationen',
        },
    },
    docs: {
        seo: {
            title: 'EVB Viewer-Dokumentation für Browser- und Desktop-Arbeitsabläufe',
            ogTitle: 'EVB Viewer Benutzerhandbuch',
            ogDescription: 'So öffnest du Dateien, bereinigst Scans und erkennst Text im Browser oder in der Desktop-App.',
        },
        hero: {
            title: 'Anleitungen für Browser- und Desktop-App',
            subtitle:
                'Starte mit der Web-App für schnelle lokale PDF-, DjVu- und Bildarbeit einschließlich OCR und wechsle dann zur Desktop-App für native Betriebssystemintegration oder größere Zusammenführungs- oder Exportaufgaben.',
        },
        guideCardAction: 'Zum Abschnitt springen',
        browserQuickstart: {
            heading: 'Browser-Schnellstart',
            intro: 'Nutze die Web-App, wenn die Aufgabe mit einem lokalen PDF, einer DjVu-Datei oder einem gängigen Bild beginnt und du sofort loslegen möchtest.',
            li1: 'Öffne ein PDF, eine DjVu-Datei oder ein unterstütztes Bild direkt im Browser-Arbeitsbereich.',
            li2: 'Nutze Suche, Notizen, Hervorhebungen, Seitenumordnung, Zuschneiden, OCR und Export, ohne die Desktop-App zu installieren. Sehr große Zusammenführungsstapel gehören auf den Desktop.',
            li3: 'Browser-Workflows eignen sich am besten für leichtere Dateien, schnelle Prüfschleifen und begrenzte Zusammenführungsstapel.',
            li4: 'OCR im Browser liest dieselben Sprachen wie die Desktop-App. Du kannst Scans vor der Texterkennung direkt im Browser bereinigen.',
        },
        chromeExtension: {
            heading: 'Chrome-Erweiterung',
            intro: 'Installiere EVB Viewer aus dem Chrome Web Store, um den integrierten PDF-Viewer von Chrome zu ersetzen und PDF- sowie DjVu-Links direkt im Arbeitsbereich von EVB Viewer zu öffnen.',
            li1: 'Öffnet Weblinks zu PDF- und DjVu-Dateien in EVB Viewer und behält die Dokumentadresse in der Adressleiste von Chrome.',
            li2: 'Führt Suche, Anmerkungen, Seitenbearbeitung, OCR, Scan-Bereinigung und DjVu-zu-PDF-Konvertierung lokal im Browser-Speicher der Erweiterung aus.',
            li3: 'Nutze während des Ladens „In Chrome öffnen“, um den Tab an Chrome zurückzugeben, oder speichere über die Statusleiste eine Kopie im Download-Ordner.',
            li4: 'Um lokale Dateien von der Festplatte zu öffnen, rufe {extensionsUrl} auf, öffne die Details von EVB Viewer und aktiviere {allowFileUrls}. Aktiviere {allowIncognito}, um sie in Inkognito-Fenstern zu nutzen.',
            allowFileUrlsLabel: 'Zugriff auf Datei-URLs zulassen',
            allowIncognitoLabel: 'Im Inkognitomodus zulassen',
            action: 'Im Chrome Web Store installieren',
        },
        bookmarks: {
            title: 'Auf dieser Seite',
            browserQuickstart: 'Browser-Schnellstart',
            chromeExtension: 'Chrome-Erweiterung',
            repository: 'Repository',
            workspaceOverview: 'Arbeitsbereichsübersicht',
            unsignedInstallation: 'Installation',
            openAndCombine: 'Dateien öffnen und kombinieren',
            tabsAndSplits: 'Tabs und geteilter Editor',
            windowManagement: 'Fensterverwaltung',
            pagesPanel: 'Seitenbereich und Sortierung',
            annotationsNotes: 'Annotationen und Notizen',
            bookmarksPanel: 'Lesezeichenbereich',
            searchNavigation: 'Suche und Navigation',
            ocrExport: 'OCR und Exporte',
            menusShortcuts: 'Menüs und Tastenkürzel',
            accessibility: 'Screenreader und Tastaturbedienung',
            license: 'Lizenz',
        },
        workspace: {
            heading: 'Arbeitsbereichsübersicht',
            intro: 'Im Browser und in der Desktop-App kannst du PDF- und DjVu-Dateien sowie Bilder öffnen, Scans bereinigen und Text erkennen.',
            li1: 'Oben: Tab-Leiste zum Öffnen, Neuordnen, Teilen und Verschieben von Tabs.',
            li2: 'Unter den Tabs: Werkzeugleiste für Speichern, Drucken, Rückgängig/Wiederholen, Zoom, Auswahl-/Handmodus, Annotationen, Scan & OCR, Suche, Weitere Werkzeuge und Einstellungen.',
            li3: 'Mitte: Dokumentanzeige mit Einzel- oder Doppelseitenlayouts.',
            li4: 'Linke Seitenleiste: Bereiche für Annotationen, Seiten, Lesezeichen und Suche.',
            li5: 'Untere Statusleiste: Dateipfad, Dateigröße, Zoom, Speicherstatus und „Im Ordner anzeigen“.',
        },
        unsigned: {
            heading: 'Desktop-Builds installieren',
            intro: 'Lade die passende Version für deinen Computer von der EVB Viewer-Website oder von der offiziellen GitHub-Release-Seite herunter.',
            li1: 'Installiere immer Dateien, die unter den {repo}-Releases veröffentlicht wurden.',
            li2: 'Windows SmartScreen kann beim eigenständigen EXE-Installer eine Warnung anzeigen; nutze dann die Windows-Schritte unten.',
            macosHeading: 'macOS (DMG):',
            macosLi1: 'Öffne das DMG und ziehe EVB Viewer in den Programme-Ordner.',
            macosLi2:
                'macOS-Builds sind mit einer Developer ID signiert und von Apple beglaubigt. Starte EVB Viewer aus dem Programme-Ordner. Wenn du diese Kopie nicht aktualisieren kannst, bitte einen Administrator darum oder installiere eine Kopie im Ordner „Programme“ in deinem Benutzerordner.',
            windowsHeading: 'Windows (EXE):',
            windowsLi1: 'Starte den EXE-Installer aus dem Downloads-Ordner.',
            windowsLi2: 'Wenn SmartScreen erscheint, klicke auf {moreInfo} und dann auf {runAnyway}.',
            windowsLi3:
                'Schließe die Einrichtung ab und starte EVB Viewer über das Startmenü oder die Desktop-Verknüpfung. Weitere Updates werden direkt in der App installiert.',
            androidHeading: 'Installation unter Android',
            androidSource:
                'Laden Sie die signierte APK von der Downloadseite von EVB Viewer herunter. Die App wird nicht über Google Play vertrieben.',
            androidVerify:
                'Nutzen Sie AppVerifier oder führen Sie {command} aus und vergleichen Sie den SHA-256-Fingerabdruck des Signaturzertifikats mit dem auf der Downloadseite.',
            androidInstall:
                'Erlauben Sie Ihrem Browser, unbekannte Apps zu installieren. Öffnen Sie die APK und tippen Sie auf „Installieren“. Danach können Sie die Berechtigung entziehen.',
            androidUpdates: 'Weitere Updates erhalten Sie in der App.',
            androidOcr: 'OCR-Sprachmodelle werden bei der ersten Verwendung der jeweiligen Sprache heruntergeladen.',
            linuxHeading: 'Linux (DEB):',
            linuxLi1:
                'Speichere deine Arbeit und schließe EVB Viewer sowie jeden damit verbundenen Assistenten vor der Installation. Installiere das DEB über deinen Paketmanager oder per Doppelklick im Software-Center.',
            linuxLi2: 'Führe im Download-Ordner {command} mit dem Namen der heruntergeladenen .deb-Datei aus.',
            linuxLi3:
                'Starte EVB Viewer nach der Installation über den App-Launcher deines Desktops. Unterstützte DEB-Installationen mit polkit und systemd erhalten Updates direkt in der App; andernfalls bietet die App einen manuellen Download an.',
        },
        commands: {
            openFile: 'Datei → Datei öffnen...',
            openRecent: 'Zuletzt verwendet',
            convertToPdf: 'In PDF konvertieren...',
            exportDocx: 'Word-Dokument exportieren…',
            exportImages: 'Bilder exportieren',
            exportMultiPageTiff: 'Mehrseitiges TIFF exportieren',
            captureRegion: 'Bereich aufnehmen',
        },
        openCombine: {
            heading: 'Dateien öffnen und kombinieren',
            intro: 'Nutze {menuPath}, um unterstützte Dateien zu öffnen. Browser-Workflows decken PDFs, DjVu-Dateien und gängige Bilder ab; der Desktop eignet sich besser für Scan-Bereinigung und größere Zusammenführungen.',
            li1: 'Unterstützte Dateitypen sind PDF, DjVu, PNG, JPG/JPEG, TIFF, BMP, WEBP und GIF.',
            li2: 'Du kannst mehrere PDFs, DjVu-Dateien oder Bilder gleichzeitig auswählen. Browser-Zusammenführungen sind speicherbegrenzt; nutze Desktop für größere Stapel.',
            li3: 'Auf dem Desktop behält eine einzelne Datei ihren Namen mit .pdf, und ein kombiniertes PDF wird ungespeichert geöffnet; „Speichern unter“ schlägt einen Namen wie {example} neben der zuerst gewählten Datei vor.',
            li4: 'Wenn bereits ein Dokument geöffnet ist, wird die kombinierte Ausgabe in einem neuen Tab geöffnet, damit die aktuelle Arbeit erhalten bleibt.',
            li5: '{openRecent} speichert den Verlauf und enthält einen Befehl zum Löschen zuletzt verwendeter Dateien.',
            convertIntro:
                'Öffnen Sie eine DjVu-Datei. Klicken Sie über der ersten Seite auf {menuPath} und wählen Sie die Einstellungen für die Konvertierung.',
        },
        tabsSplits: {
            heading: 'Tabs und geteilter Editor',
            intro: 'Tabs unterstützen Ziehen zum Neuordnen, Schließen per Mittelklick, Ungespeichert-Anzeigen und Kontextaktionen.',
            li1: 'Rechtsklick auf den PDF-Tab → Bereich nach rechts teilen. Beide Bereiche zeigen dieselbe Datei.',
            li2: 'Scrollen Sie im rechten Bereich. Links bleibt Ihre Lesestelle sichtbar.',
            li3: 'Geteilte Bereiche enthalten einen ziehbaren Trenner, damit du den Layoutplatz neu ausbalancieren kannst.',
            li4: 'Schließen Sie den rechten Tab mit ×. Der ursprüngliche Tab bleibt geöffnet.',
        },
        windowMgmt: {
            heading: 'Fensterverwaltung',
            intro: 'EVB Viewer kann Tabs zwischen nativen Fenstern verschieben und ganze Arbeitsbereiche zusammenführen.',
            li1: '{menuPath} löst den aktuellen Tab ab.',
            li2: '{menuPath} überträgt den Tab in ein anderes geöffnetes EVB-Viewer-Fenster.',
            li3: '{menuPath} verschiebt alle Tabs in ein ausgewähltes Zielfenster.',
            li4: 'Wenn eine Übertragung ein Quellfenster leert, wird dieses Quellfenster automatisch geschlossen.',
            li5: 'Das Tab-Kontextmenü enthält Befehle, um einzelne Tabs in ein anderes Fenster zu verschieben.',
        },
        pagesPanel: {
            heading: 'Seitenbereich und Sortierung',
            li1: 'Klicke auf eine Miniaturansicht, um zu einer Seite zu springen.',
            li2: 'Nutze {shift} + Klick für Bereichsauswahl und {cmdCtrl} + Klick zum Umschalten der Mehrfachauswahl.',
            li3: 'Die Auswahlwerkzeugleiste unterstützt Drehen, Extrahieren in ein neues PDF, Seitenexport, Löschen und schnelles Abwählen.',
            li4: 'Klicke mit der rechten Maustaste auf ausgewählte Miniaturen für Seiten-Kontextaktionen: davor/danach einfügen, alles auswählen, Auswahl umkehren.',
            li5: 'Ziehe Miniaturen, um Seiten neu zu ordnen.',
            li6: 'Lege externe Dateien zwischen Miniaturen ab, um Seiten direkt in das Dokument einzufügen.',
        },
        annotations: {
            heading: 'Annotationen und Notizen',
            intro: 'Der Annotationsbereich bietet Erstellungswerkzeuge, Stilsteuerungen und Notizverwaltung.',
            li1: 'Werkzeuge umfassen freien Text, Freihandzeichnen, Haftnotiz, Hervorhebung, Unterstreichung, Wellenlinie, Durchstreichung, Rechteck, Kreis, Linie und Pfeil. Der Grafiktablett-Modus hält Werkzeuge aktiv und verwendet eine feste Strichstärke (ohne Stiftdruckempfindlichkeit).',
            li2: 'Der Stil-Editor steuert Werkzeugfarbe, Kontur/Füllung, Stärke und Textgröße, wo relevant.',
            li3: 'Haftnotizen können aus ausgewähltem Text erstellt oder an beliebiger Position auf einer Seite platziert werden.',
            li4: 'Die Notizliste unterstützt Filtern, schnellen Fokus, Textkopie und Löschaktionen.',
            li5: 'Ein Doppelklick auf eine Notiz öffnet ihr Popup-Notizfenster für fokussierte Bearbeitung.',
        },
        bookmarksPanelSection: {
            heading: 'Lesezeichenbereich',
            li1: 'Anzeigemodi: nur oberste Ebene, vollständig erweitert oder aktueller Pfad erweitert.',
            li2: 'Der Bearbeitungsmodus ermöglicht Erstellen, Umbenennen, Einfügen von Geschwistern/Kindern und Löschen von Lesezeichen.',
            li3: 'Lesezeichen-Kontextaktionen umfassen Fett, Kursiv und benutzerdefinierte Textfarbe.',
            li4: 'Der Stilbereich lässt dich Stil an einem Startlesezeichen setzen und auf einen zusammenhängenden Bereich anwenden.',
            li5: 'Wähle in der Desktop-App „Lesezeichen bearbeiten“. Ziehe ein Lesezeichen am Anfasser, um es neu anzuordnen oder zu verschachteln.',
        },
        search: {
            heading: 'Suche und Navigation',
            li1: 'Drücke {shortcut}, um zum Suchtab der Seitenleiste zu springen.',
            li2: 'Die Suche läuft über alle Seiten und zeigt beim Indizieren großer Dokumente den Fortschritt.',
            li3: 'Nutze {enter} für den nächsten Treffer und {shiftEnter} für den vorherigen Treffer.',
            li4: 'Klicke auf ein Suchergebnis, um direkt zu dieser Fundstelle im Dokument zu springen.',
            li5: 'Das Seitenauswahlmenü steuert schnelle Seitensprünge und funktioniert mit benutzerdefinierten Seitenlabels.',
        },
        ocrExport: {
            heading: 'OCR und Exporte',
            intro: 'Scans bereinigen, Text erkennen und durchsuchbare PDFs speichern: Das geht im Browser, in der Chrome-Erweiterung und in der Desktop-App.',
            li1: 'Das OCR-Popup unterstützt alle Seiten, aktuelle Seite oder benutzerdefinierte Bereiche.',
            li2: 'Suche Sprachen nach Name oder Code; die Auswahl gruppiert sie in Ausgewählt, Installiert und Zum Herunterladen verfügbar.',
            li3: 'Du kannst laufende OCR abbrechen und den Fortschritt seitenweise überwachen.',
            li4: 'Nach Abschluss der OCR ist das Dokument durchsuchbar und bereit für Textexport.',
            li5: '{command} ist im Menü „Datei“, unter „Weitere Werkzeuge“, in „Text prüfen“ und nach Abschluss im OCR-Dialog verfügbar.',
            li6: '{exportImages} und {exportTiff} bieten Auswahl des Seitenumfangs (alle/aktuelle/Bereich/ausgewählte).',
            li7: '{captureRegion} kopiert einen ausgewählten Bereich in die Zwischenablage; drücke {esc}, um den Erfassungsmodus abzubrechen.',
        },
        menusShortcuts: {
            heading: 'Menüs und Tastenkürzel',
            menuCol: 'Menü',
            menuActionsCol: 'Was gesteuert wird',
            actionCol: 'Aktion',
            shortcutCol: 'Tastenkürzel',
            menuFile: 'Datei',
            menuFileActions:
                'Datei öffnen, Zuletzt geöffnet, Dateien zu PDF kombinieren, Speichern, Speichern unter, Drucken, PDF exportieren… (Desktop), Word-Dokument/Bilder/TIFF exportieren, PDF-Wartung, Neuer Tab, Geschlossenen Tab wiederherstellen, Tab schließen',
            menuActions: 'Bearbeiten',
            menuActionsActions:
                'Rückgängig, Wiederholen, Ausschneiden, Kopieren, Als Absätze kopieren, Einfügen, Alles auswählen, Suchen / Weitersuchen / Rückwärts suchen',
            menuPages: 'Seiten',
            menuPagesActions:
                'Seiten löschen, extrahieren, drehen, einfügen, zuschneiden, Seitengrößen angleichen, Seiten nummerieren und Leere Seite einfügen (Desktop)',
            menuView: 'Ansicht',
            menuViewActions:
                'Zoom, Seitenlayout, Seiten von rechts nach links (Desktop), Ansicht drehen, Seitennavigation, Hand-/Textauswahl, Bereich aufnehmen, Seitenleiste, Vollbild, Bereiche teilen und maximieren, Grafiktablett-Modus, Neues Whiteboard',
            menuAnnotate: 'Kommentieren',
            menuAnnotateActions:
                'Seitenleiste „Anmerkungen“ (Hervorheben, Unterstreichen, Durchstreichen, Wellenlinie, Text, Zeichnen, Formen), Notiz hinzufügen, Bild aus Datei einfügen, Bild aus Zwischenablage einfügen',
            menuScanOcr: 'Scan & OCR',
            menuScanOcrActions: 'Scan bereinigen, Text erkennen (OCR), Text prüfen',
            menuWindow: 'Fenster',
            menuWindowActions: 'Tab in ein neues oder bestehendes Fenster verschieben, Fenster zusammenführen',
            menuHelp: 'Hilfe',
            menuHelpActions:
                'Benutzerhandbuch, Tastenkürzel, Problem melden, Fehlerbehebung (Task-Manager und Protokolle), Danksagungen sowie Nach Updates suchen und Über EVB Viewer (Windows/Linux)',
            shortcutOpenFile: 'Datei öffnen',
            shortcutSave: 'Speichern',
            shortcutSaveAs: 'Speichern unter',
            shortcutExportDocx: 'Word-Dokument exportieren',
            shortcutNewTab: 'Neuer Tab',
            shortcutCloseTab: 'Tab schließen',
            shortcutUndo: 'Rückgängig',
            shortcutRedo: 'Wiederholen',
            shortcutZoomIn: 'Vergrößern',
            shortcutZoomOut: 'Verkleinern',
            shortcutActualSize: 'Tatsächliche Größe',
            shortcutFitWidth: 'Breite anpassen',
            shortcutFitHeight: 'Höhe anpassen',
            shortcutSplitEditor: 'Neuer Bereich rechts',
            shortcutFind: 'Im Dokument suchen',
            shortcutCycleTabs: 'Tabs durchlaufen',
            contextMenuNote:
                'Die meisten Bearbeitungs- und Layoutsteuerungen sind sowohl über Menüs als auch über Tab-/Seiten-Kontextmenüs verfügbar.',
            repoNote: 'Fehler und Funktionswünsche findest du im Projekt-Repository.',
        },
        accessibility: {
            heading: 'Screenreader und Tastaturbedienung',
            intro: 'Die Desktop-App stellt Menüs, Werkzeugleiste, Seitenleiste, Einstellungen, Dialoge und sichtbare PDF-Seiten für Screenreader des Betriebssystems bereit (VoiceOver unter macOS, Sprachausgabe und NVDA unter Windows, Orca unter Linux).',
            li1: 'PDF-Dateien mit Struktur-Tags stellen Überschriften, Links, Abbildungen mit Alternativtext und Textläufe bereit; ungetaggte PDFs stellen Textläufe in Lesereihenfolge bereit, und Seitenanmerkungen erscheinen sowohl nach dem Seitentext als auch in der Seitenleiste „Anmerkungen“.',
            li2: 'Mit Screenreadern kannst du Text in PDF- und DjVu-Dokumenten auswählen. Reine Bildscans benötigen zuerst OCR. Fokussiere einen Anfasser der Scanbereinigung und verschiebe ihn mit den Pfeiltasten. Halte die Umschalttaste gedrückt, um ihn weiter zu verschieben.',
            li3: 'Automatisierte Prüfungen des Barrierefreiheitsbaums laufen erfolgreich; praktische Sprachausgabe-Tests mit VoiceOver, Sprachausgabe, NVDA und Orca laufen noch.',
        },
        license: {
            heading: 'Lizenz',
            text: 'MIT. Copyright © 2026 Eugene Barsky.',
        },
    },
    languages: {
        en: 'English',
        ru: 'Русский',
        fr: 'Français',
        de: 'Deutsch',
        es: 'Español',
        it: 'Italiano',
        pt: 'Português',
        nl: 'Nederlands',
    },
} as const;
