export default {
    app: {
        title: 'EVB Viewer',
        description:
            'Offline-Werkzeuge zum Bereinigen roher Scans und von DjVu-Dateien, für OCR, Annotationen und PDF-Export auf macOS, Windows und Linux. Kostenlos und unter der MIT-Lizenz.',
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
            androidDescription:
                'EVB Viewer im Web nutzen oder für Android, macOS, Windows oder Linux herunterladen. Scans öffnen, Text erkennen und durchsuchbare PDFs speichern.',
            ogTitle: 'EVB Viewer für Dokumentarbeit im Web und auf dem Desktop',
            ogDescription:
                'Verwandle rohe Scans und DjVu-Dateien mit Offline-Bereinigung, OCR, Annotationen und Export auf macOS, Windows und Linux in durchsuchbare, annotierbare PDFs. Kostenlos und unter der MIT-Lizenz.',
        },
        hero: {
            lede: 'EVB Viewer bereinigt rohe Scans und DjVu-Dateien, erkennt ihren Text und speichert durchsuchbare, annotierbare PDFs. Es läuft offline unter macOS, Windows und Linux, ist kostenlos und MIT-lizenziert.',
            title: 'Rohe Scans in durchsuchbare PDFs verwandeln',
            iosWebApp: 'Auf dem iPhone oder iPad die Web-App verwenden.',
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
            ariaLabel: 'Aufnahme von EVB Viewer: Ein roher Scan von 1880 wird bereinigt, auf Deutsch erkannt und nach „Edessa“ durchsucht.',
            play: 'Aufnahme abspielen',
            pause: 'Aufnahme anhalten',
            position: 'Position in der Aufnahme',
            caption: 'Ein gemeinfreier Scan von 1880, zuerst in 3D und dann in EVB Viewer.',
        },
        installers: {
            heading: 'Desktop-Downloads',
            description:
                'Desktop-Builds ergänzen Scan-Bereinigung, native Betriebssystemintegration und umfangreichere Arbeitsabläufe wie große Zusammenführungen. Der empfohlene Installer richtet sich nach deinem aktuellen Gerät, aber jeder Build bleibt auswählbar.',
            loading: 'Links zur neuesten Version werden geladen...',
            error: 'Release-Artefakte konnten im Moment nicht geladen werden.',
            retry: 'Erneut versuchen',
            selectLabel: 'Installer auswählen',
            details: '{name} · {size}',
            downloadSelected: 'Ausgewählten Installer herunterladen',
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
                macos: 'Für Macs mit Apple Silicon (Chips der M-Serie).',
                windows: 'Die meisten Windows-PCs nutzen Intel/AMD 64-bit; wähle ARM64 für Snapdragon- oder ARM-Geräte.',
                linux: 'DEB-Pakete für Ubuntu, Debian und davon abgeleitete Distributionen.',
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
                    title: 'OCR in 30 Sprachen',
                    text: 'Tesseract mit den tessdata_best-Modellen fügt eine durchsuchbare Textebene hinzu. Englisch und Russisch sind enthalten; andere Sprachen werden einmalig geladen, wenn du sie auswählst.',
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
                    text: 'Speichere das Ergebnis als PDF oder exportiere Seiten als PNG, JPG, TIFF oder DOCX.',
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
                    answer: 'Nein. Die Desktop-App bereinigt, erkennt, annotiert und exportiert Dokumente auf deinem Computer und funktioniert offline. Die Browser-App und die Chrome-Erweiterung verarbeiten geöffnete Dateien lokal in deinem Browser.',
                },
                languages: {
                    question: 'Welche Sprachen erkennt die OCR?',
                    answer: 'Rund 30, darunter Englisch, Deutsch, Französisch, Russisch, Griechisch, Hebräisch, Arabisch und Syrisch. Englisch und Russisch sind enthalten; andere Modelle werden bei der ersten Auswahl einmalig geladen. Die Browser-App liest dieselben Sprachen.',
                },
                formats: {
                    question: 'Welche Dateien öffnet es?',
                    answer: 'PDF, DjVu, PNG, JPEG, TIFF, BMP, WebP und GIF. Mehrere davon lassen sich zu einem PDF zusammenführen.',
                },
                browser: {
                    question: 'Kann ich es ohne Installation nutzen?',
                    answer: 'Ja, unter {webAppUrl}. Die Browser-App öffnet lokale PDFs, DjVu-Dateien und Bilder, führt OCR in denselben Sprachen wie die Desktop-App aus und bearbeitet, speichert, kombiniert und optimiert auch große Dokumente; für das Erstellen eines bereinigten Scans braucht es noch die Desktop-App.',
                },
                chromeExtension: {
                    question: 'Gibt es eine Chrome-Erweiterung?',
                    answer: 'Ja, im Chrome Web Store. Sie ersetzt den integrierten PDF-Viewer von Chrome und öffnet PDF- und DjVu-Links direkt in EVB Viewer mit Suche, Anmerkungen, Seitenbearbeitung, OCR und Scan-Bereinigung, wobei alles lokal im Browser bleibt. Aktiviere „Zugriff auf Datei-URLs zulassen“ in den Erweiterungseinstellungen von Chrome, um auch lokale Dateien zu öffnen.',
                },
                assistant: {
                    question: 'Nutzt es KI?',
                    answer: 'EVB Assistant ist optional und standardmäßig deaktiviert. Wenn du ihn aktivierst, verwendet er dein eigenes Codex- oder Claude-Konto und kann einen lokalen MCP-Server bereitstellen; Scan-Bereinigung, OCR, Suche und Export verwenden ihn nie.',
                },
            },
        },
        entryPoints: {
            heading: 'Wähle den passenden Einstieg',
            description:
                'Starte in der Web-App für schnelle lokale Dateien, füge die Chrome-Erweiterung hinzu, um PDF- und DjVu-Links direkt in Chrome zu öffnen, oder installiere die Desktop-App für native Betriebssystemintegration und umfangreichere Aufgaben.',
            web: {
                title: 'Web-App',
                description:
                    'Am besten, um lokale PDFs, DjVu-Dateien und gängige Bilder sofort zu öffnen und anschließend ohne Installation zu prüfen, zu markieren und zu exportieren.',
                point1: 'Arbeitsabläufe für PDF, DjVu und Bilder',
                point2: 'Keine Installations- oder Update-Hürden',
                point3: 'Ideal für schnelle Prüfung, Markup, Seitenbearbeitung, OCR und Export',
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
                    'Am besten für Scan-Bereinigung, native Betriebssystemintegration, größere Zusammenführungen und Arbeitsabläufe, die mehr brauchen als Browser-Speichergrenzen.',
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
                'Sieh, was EVB Viewer heute im Browser abdeckt und was die Desktop-App für Scan-Bereinigung, native Betriebssystemintegration und größere Aufgaben ergänzt.',
        },
        hero: {
            badge: 'Native Scan-Bereinigung und OCR',
            title: 'Rohe Scans bereinigen, dann das PDF durchsuchen und annotieren',
            subtitle:
                'EVB Viewer funktioniert offline auf macOS, Windows und Linux. Die native Rust-Engine richtet Seiten gerade aus, entfernt kleine Flecken, binarisiert, beschneidet und teilt Doppelseiten. Die Tesseract-OCR mit tessdata-best-Modellen unterstützt 30 Sprachen. Der Ablauf ist für Archivare, Bibliothekare, Historiker, Philologen und Menschen gedacht, die persönliche Scanbibliotheken pflegen.',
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
                    'Browser-Workflows öffnen lokale PDFs, DjVu-Dateien und gängige Bilder. Die Desktop-App ergänzt Scan-Bereinigung und vermeidet Browser-Speichergrenzen bei umfangreicheren Aufgaben.',
            },
            ocr: {
                title: 'OCR mit durchsuchbarer Ausgabe',
                description:
                    'OCR läuft lokal im Browser und in Desktop-Builds und hält das durchsuchbare Ergebnis im bearbeiteten Dokument. Beide lesen dieselben rund 30 Sprachen.',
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
                'Eine typische EVB-Viewer-Sitzung beginnt mit schneller Arbeit im Browser und wechselt zum Desktop, wenn Scan-Bereinigung oder der Umfang es erfordern.',
            load: {
                title: 'Im Browser starten',
                body: 'Öffne ein lokales PDF, eine DjVu-Datei oder ein Bild sofort, wenn eine Installation die Aufgabe bremsen würde.',
            },
            review: {
                title: 'Prüfen und kommentieren',
                body: 'Suche, kommentiere, markiere, vergleiche und ordne Seiten neu, ohne den Arbeitsbereich zu verlassen.',
            },
            edit: {
                title: 'Für Bereinigung oder Skalierung zum Desktop wechseln',
                body: 'Installiere die Desktop-App für Scan-Bereinigung, native Betriebssystemintegration und größere Zusammenführungs- oder Exportaufgaben.',
            },
            export: {
                title: 'Ergebnis exportieren',
                body: 'Speichere das Ergebnis im Format, das der Arbeitsablauf braucht, statt das Dokument anderswo neu aufzubauen.',
            },
        },
        platforms: {
            heading: 'Verfügbarkeitsmatrix',
            description: 'EVB Viewer deckt die Web-App, eine Chrome-Erweiterung und drei Desktop-Betriebssysteme ab.',
            colOs: 'Oberfläche',
            colArch: 'Verfügbarkeit',
            colInstallers: 'Auslieferung',
            web: 'Web-App',
            webArch: 'Moderner Desktop-Browser',
            webInstallers: 'Keine Installation',
            chrome: 'Chrome',
            chromeExtension: 'Chrome-Erweiterung',
            chromeArch: 'Chrome 128+ und Chromium-Browser',
            chromeInstallers: 'Chrome Web Store',
            macOs: 'macOS',
            macArch: 'arm64',
            macInstallers: 'DMG',
            windows: 'Windows',
            winArch: 'x64, arm64',
            winInstallers: 'NSIS-Setup-EXE',
            linux: 'Linux',
            linuxArch: 'x64, arm64',
            android: 'Android',
            androidArch: 'arm64, Android 10+',
            androidInstallers: 'Signierte APK, Updates in der App',
            linuxInstallers: 'DEB',
        },
    },
    docs: {
        seo: {
            title: 'EVB Viewer-Dokumentation für Browser- und Desktop-Arbeitsabläufe',
            ogTitle: 'EVB Viewer Benutzerhandbuch',
            ogDescription:
                'Starte mit der Browser-App für lokale Dateien und OCR und installiere dann die Desktop-App, wenn du Scan-Bereinigung, native Betriebssystemintegration oder größere Zusammenführungs- oder Exportaufgaben brauchst.',
        },
        hero: {
            title: 'Anleitungen für Browser- und Desktop-App',
            subtitle:
                'Starte mit der Web-App für schnelle lokale PDF-, DjVu- und Bildarbeit einschließlich OCR und wechsle dann zur Desktop-App für Scan-Bereinigung, native Betriebssystemintegration oder größere Zusammenführungs- oder Exportaufgaben.',
        },
        guideCardAction: 'Zum Abschnitt springen',
        browserQuickstart: {
            heading: 'Browser-Schnellstart',
            intro: 'Nutze die Web-App, wenn die Aufgabe mit einem lokalen PDF, einer DjVu-Datei oder einem gängigen Bild beginnt und du sofort loslegen möchtest.',
            li1: 'Öffne ein PDF, eine DjVu-Datei oder ein unterstütztes Bild direkt im Browser-Arbeitsbereich.',
            li2: 'Nutze Suche, Notizen, Hervorhebungen, Seitenumordnung, Zuschneiden, OCR und Export, ohne die Desktop-App zu installieren. Sehr große Zusammenführungsstapel gehören auf den Desktop.',
            li3: 'Browser-Workflows eignen sich am besten für leichtere Dateien, schnelle Prüfschleifen und begrenzte Zusammenführungsstapel.',
            li4: 'OCR im Browser liest dieselben Sprachen wie die Desktop-App; für Scan-Bereinigung wechsle zur Desktop-App.',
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
            action: 'Aus dem Chrome Web Store installieren',
        },
        bookmarks: {
            title: 'Auf dieser Seite',
            browserQuickstart: 'Browser-Schnellstart',
            chromeExtension: 'Chrome-Erweiterung',
            repository: 'Repository',
            workspaceOverview: 'Arbeitsbereichsübersicht',
            unsignedInstallation: 'Nicht signierte Builds installieren',
            openAndCombine: 'Dateien öffnen und kombinieren',
            tabsAndSplits: 'Tabs und geteilter Editor',
            windowManagement: 'Fensterverwaltung',
            pagesPanel: 'Seitenbereich und Sortierung',
            annotationsNotes: 'Annotationen und Notizen',
            bookmarksPanel: 'Lesezeichenbereich',
            searchNavigation: 'Suche und Navigation',
            ocrExport: 'OCR und Exporte',
            menusShortcuts: 'Menüs und Tastenkürzel',
            license: 'Lizenz',
        },
        workspace: {
            heading: 'Arbeitsbereichsübersicht',
            intro: 'EVB Viewer ist ein Dokumentarbeitsbereich für Browser und Desktop. Der Browser öffnet lokale PDFs, DjVu-Dateien und Bilder und führt OCR aus; der Desktop ergänzt Scan-Bereinigung, native Betriebssystemintegration und mehr Spielraum für große Aufgaben.',
            li1: 'Oben: Tab-Leiste zum Öffnen, Neuordnen, Teilen und Verschieben von Tabs.',
            li2: 'Unter den Tabs: Werkzeugleiste für Speichern, Export, OCR, Zoom, Auswahl-/Handmodus und Einstellungen.',
            li3: 'Mitte: Dokumentanzeige mit Einzel- oder Doppelseitenlayouts.',
            li4: 'Linke Seitenleiste: Bereiche für Annotationen, Seiten, Lesezeichen und Suche.',
            li5: 'Untere Statusleiste: Dateipfad, Dateigröße, Zoom, Speicherstatus und "im Ordner anzeigen".',
        },
        unsigned: {
            heading: 'Desktop-Builds installieren',
            intro: 'Nutze Desktop-Builds für Scan-Bereinigung, native Betriebssystemintegration und umfangreichere Arbeitsabläufe wie große Zusammenführungen. Lade Installer aus dem EVB-Viewer-Downloadbereich oder aus den offiziellen Releases herunter.',
            li1: 'Installiere immer Dateien, die unter den {repo}-Releases veröffentlicht wurden.',
            li2: 'Wenn dein Betriebssystem eine Warnung zeigt, nutze die plattformspezifischen Schritte unten.',
            macosHeading: 'macOS (DMG):',
            macosLi1: 'Öffne das DMG und ziehe EVB Viewer in den Programme-Ordner.',
            macosLi2: 'Wenn macOS die App beim ersten Start blockiert, klicke mit der rechten Maustaste auf die App und wähle {open}.',
            macosLi3: 'Falls nötig: Systemeinstellungen > Datenschutz & Sicherheit, dann {openAnyway} anklicken.',
            windowsHeading: 'Windows (EXE):',
            windowsLi1: 'Starte den EXE-Installer aus dem Downloads-Ordner.',
            windowsLi2: 'Wenn SmartScreen erscheint, klicke auf {moreInfo} und dann auf {runAnyway}.',
            windowsLi3: 'Schließe die Einrichtung ab und starte EVB Viewer über das Startmenü oder die Desktop-Verknüpfung.',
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
            linuxLi1: 'Installiere mit deinem Paketmanager oder doppelklicke das DEB in deinem Software-Center.',
            linuxLi2: 'CLI-Option: {command}.',
            linuxLi3: 'Starte EVB Viewer nach der Installation über den App-Launcher deines Desktops.',
        },
        openCombine: {
            heading: 'Dateien öffnen und kombinieren',
            intro: 'Nutze {menuPath}, um unterstützte Dateien zu öffnen. Browser-Workflows decken PDFs, DjVu-Dateien und gängige Bilder ab; der Desktop eignet sich besser für Scan-Bereinigung und größere Zusammenführungen.',
            li1: 'Unterstützte Dateitypen sind PDF, DjVu, PNG, JPG/JPEG, TIFF, BMP, WEBP und GIF.',
            li2: 'Du kannst mehrere PDFs, DjVu-Dateien oder Bilder gleichzeitig auswählen. Browser-Zusammenführungen sind speicherbegrenzt; nutze Desktop für größere Stapel.',
            li3: 'Die Benennung erzeugter Dateien folgt der ersten ausgewählten Datei, zum Beispiel {example}.',
            li4: 'Wenn bereits ein Dokument geöffnet ist, wird die kombinierte Ausgabe in einem neuen Tab geöffnet, damit die aktuelle Arbeit erhalten bleibt.',
            li5: '{openRecent} speichert den Verlauf und enthält einen Befehl zum Löschen zuletzt verwendeter Dateien.',
            convertIntro:
                '{menuPath} hat zwei Verhaltensweisen: Im DjVu-Modus öffnet es DjVu-Konvertierungsoptionen; andernfalls öffnet es die Dateiauswahl und erstellt aus den gewählten Quellen ein PDF.',
        },
        tabsSplits: {
            heading: 'Tabs und geteilter Editor',
            intro: 'Tabs unterstützen Ziehen zum Neuordnen, Schließen per Mittelklick, Ungespeichert-Anzeigen und Kontextaktionen.',
            li1: 'Klicke mit der rechten Maustaste auf einen Tab, um Kontextbefehle für Teilen, Fokus, Tab verschieben/kopieren und Fensterübertragung zu öffnen.',
            li2: '{menuPath} teilt nach rechts, links, oben oder unten.',
            li3: 'Geteilte Bereiche enthalten einen ziehbaren Trenner, damit du den Layoutplatz neu ausbalancieren kannst.',
            li4: '{command} wechselt den aktiven Bereich, ohne Dateien zu verschieben.',
            li5: '{moveTab} verschiebt den Tab; {copyTab} dupliziert den Ansichtsstatus.',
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
            li1: 'Werkzeuge umfassen freien Text, Hervorhebung, Unterstreichung, Durchstreichung, Rechteck, Kreis, Linie und Pfeil.',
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
            li5: 'Drag-and-drop unterstützt das Neuordnen des Lesezeichenbaums.',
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
            intro: 'Exporte sind im gesamten Produkt verfügbar. OCR läuft lokal im Browser und in Desktop-Builds in denselben Sprachen; die Scan-Bereinigung ist in der Chrome-Erweiterung und in Desktop-Builds verfügbar.',
            li1: 'Das OCR-Popup unterstützt alle Seiten, aktuelle Seite oder benutzerdefinierte Bereiche.',
            li2: 'Die Sprachauswahl ist nach Schriftfamilien gruppiert, damit die Einrichtung schneller geht.',
            li3: 'Du kannst laufende OCR abbrechen und den Fortschritt seitenweise überwachen.',
            li4: 'Nach Abschluss der OCR ist das Dokument durchsuchbar und bereit für Textexport.',
            li5: '{command} ist in der Werkzeugleiste und im OCR-Popup verfügbar.',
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
                'Datei öffnen, Zuletzt geöffnet, Speichern, Speichern unter, DOCX/Bilder/TIFF exportieren, In PDF konvertieren, Neuer Tab, Tab schließen',
            menuActions: 'Aktionen',
            menuActionsActions: 'Rückgängig, Wiederholen, Kopieren',
            menuPages: 'Seiten',
            menuPagesActions: 'Ausgewählte Seiten löschen, ausgewählte Seiten extrahieren, drehen, Seiten einfügen',
            menuView: 'Ansicht',
            menuViewActions: 'Zoom-Steuerung, Anpassungsmodi, Seitenlayoutmodi, Editorbereiche teilen/fokussieren/verschieben/kopieren',
            menuWindow: 'Fenster',
            menuWindowActions:
                'Aktiven Tab in neues Fenster verschieben, aktiven Tab in anderes Fenster verschieben, dieses Fenster zusammenführen in',
            menuHelp: 'Hilfe',
            menuHelpActions: 'Über EVB Viewer',
            shortcutOpenFile: 'Datei öffnen',
            shortcutSave: 'Speichern',
            shortcutSaveAs: 'Speichern unter',
            shortcutExportDocx: 'DOCX exportieren',
            shortcutNewTab: 'Neuer Tab',
            shortcutCloseTab: 'Tab schließen',
            shortcutUndo: 'Rückgängig',
            shortcutRedo: 'Wiederholen',
            shortcutZoomIn: 'Vergrößern',
            shortcutZoomOut: 'Verkleinern',
            shortcutActualSize: 'Tatsächliche Größe',
            shortcutFitWidth: 'Breite anpassen',
            shortcutFitHeight: 'Höhe anpassen',
            shortcutSplitEditor: 'Editor nach rechts teilen',
            shortcutFind: 'Im Dokument suchen',
            shortcutCycleTabs: 'Tabs durchlaufen',
            contextMenuNote:
                'Die meisten Bearbeitungs- und Layoutsteuerungen sind sowohl über Menüs als auch über Tab-/Seiten-Kontextmenüs verfügbar.',
            repoNote: 'Fehler und Funktionswünsche findest du im Projekt-Repository.',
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
