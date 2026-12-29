export default {
    app: {
        title: 'EVB Viewer',
        description:
            "Outils hors ligne pour nettoyer des scans bruts et des fichiers DjVu, effectuer l'OCR, ajouter des annotations et exporter des PDF dans le navigateur et sur macOS, Windows, Linux et Android. Gratuit et sous licence MIT.",
        seo: { titleTemplate: '{title} · EVB Viewer' },
    },
    header: {
        nav: {
            home: 'Accueil',
            features: 'Fonctionnalités',
            docs: 'Documentation',
        },
        github: 'GitHub',
    },
    colorMode: {
        switchToDark: 'Passer en mode sombre',
        switchToLight: 'Passer en mode clair',
    },
    footer: {
        copyright: 'Copyright © 2026 {author}',
        author: 'Eugene Barsky',
        docs: 'Documentation',
        features: 'Fonctionnalités',
        viewSource: 'Voir le code source',
        privacy: 'Confidentialité',
        license: 'Licence MIT',
        linksLabel: 'Liens du site',
        sentryAcknowledgement: {
            message: 'Merci à Sentry de soutenir EVB Viewer par l’intermédiaire de son programme open source.',
            linkLabel: 'En savoir plus sur Sentry pour l’open source',
        },
    },
    tutorials: {
        computer: 'Ordinateur',
        phone: 'Navigateur mobile',
        android: 'Application Android',
        mac: 'Application Mac',
        browser: 'Navigateur',
        written: 'Guide écrit',
        silent: 'Vidéo sans son',
        english: 'La vidéo montre l’interface en anglais.',
        progress: 'Étape {current} sur {count}',
        steps: 'Marche à suivre',
        enlarged: 'Détail agrandi',
        previous: 'Étape précédente',
        next: 'Étape suivante',
        replay: 'Revoir l’étape',
        speed: 'Vitesse',
        expand: 'Agrandir le guide',
        collapse: 'Réduire le guide',
        unavailable: 'Ce guide n’est pas encore disponible pour cette interface. Choisissez une autre option.',
        failed: 'Vidéo indisponible. Suivez les étapes ci-dessous.',
        related: 'À lire aussi',
        layout: 'Interface',
        original: 'Dans la vidéo',
        wide: 'Sur une barre d’outils large, cliquez sur les ciseaux.',
        title: 'Tutoriels',
        overview: 'De courtes vidéos et des instructions pas à pas pour EVB Viewer.',
        copy: 'Copier le lien',
        copied: 'Lien copié',
        manualCopy: 'Copiez ce lien manuellement :',
        search: 'Rechercher un tutoriel',
        empty: 'Aucun résultat. Essayez un autre mot.',
        reset: 'Afficher tous les tutoriels',
        pages: 'Organiser les pages',
        reading: 'Lire et naviguer',
        scans: 'Nettoyer les scans et reconnaître le texte',
        share: 'Annoter et partager',
        files: 'Convertir et réparer des fichiers',
        extractPages: {
            aliases: 'diviser scinder un pdf en fichiers séparer une page découper',
            title: 'Sélectionner et extraire des pages d’un PDF',
            description: 'Enregistrez les pages de votre choix dans un PDF distinct. Dans la vidéo, nous gardons les pages 2, 3 et 5.',
            open: 'Ouvrir l’onglet Pages',
            openText:
                'Ouvrez le PDF et choisissez Pages dans le panneau latéral. Sur téléphone, le bouton du panneau se trouve à côté du menu.',
            select: 'Cocher les pages',
            selectText:
                'Survolez une vignette et cochez la case en haut à gauche. Sur téléphone, la case est déjà visible. Un clic sur la vignette elle-même ne fait qu’afficher la page.',
            extract: 'Extraire vers un nouveau PDF',
            extractText:
                'Au bas du panneau, choisissez la feuille avec une flèche vers le bas. Si une fenêtre s’ouvre, enregistrez le fichier sous un nouveau nom. Sinon, retrouvez-le dans vos téléchargements.',
        },
    },
    home: {
        seo: {
            title: 'Application web EVB Viewer et téléchargements bureau',
            description:
                'Utilisez EVB Viewer sur le Web ou téléchargez-le pour Android, macOS, Windows ou Linux. Ouvrez des scans, lancez la reconnaissance de texte et créez des PDF consultables.',
            ogTitle: 'EVB Viewer pour le travail documentaire web et bureau',
        },
        hero: {
            lede: 'EVB Viewer nettoie les scans bruts et les fichiers DjVu, reconnaît leur texte et enregistre des PDF recherchables et annotables. Il fonctionne hors ligne sur macOS, Windows et Linux, gratuitement et sous licence MIT.',
            title: 'Transformez des scans bruts en PDF recherchables',
            iosWebApp: 'Sur iPhone ou iPad, utilisez l’application web.',
            legacyWindowsWebApp: 'Sous Windows 7, 8 ou 8.1, utilisez l’application web dans Firefox 115 ESR.',
            downloadFor: 'Télécharger pour {platform}',
            downloadForArch: 'Télécharger pour {platform} ({arch})',
            downloadInstaller: 'Télécharger {installerLabel}',
            browseInstallers: 'Voir tous les installateurs',
            chromeExtension: 'Extension Chrome',
            openInBrowser: 'Utiliser dans le navigateur',
            detectionUnavailable:
                'La détection automatique de l’installateur n’est pas disponible. Vous pouvez toujours ouvrir l’application web ou choisir un build bureau ci-dessous.',
            suggestedDevice: 'Build bureau suggéré : {installerLabel}',
            published: 'Publié le {date}',
        },
        film: {
            ariaLabel: 'Après reconnaissance du texte allemand du livre de 1880, EVB Viewer trouve deux occurrences d’« Edessa ».',
            play: "Lire l'enregistrement",
            pause: "Mettre l'enregistrement en pause",
            position: "Position dans l'enregistrement",
            caption:
                'Nous nettoyons les pages numérisées d’un livre de 1880, lançons la reconnaissance du texte allemand et recherchons « Edessa ».',
        },
        installers: {
            heading: 'Téléchargements',
            description:
                'Choisissez la version adaptée à votre appareil. Vous pouvez aussi nettoyer les pages numérisées et reconnaître le texte dans le navigateur.',
            loading: 'Chargement des liens de la dernière version...',
            error: 'Impossible de charger les artefacts de version pour le moment.',
            retry: 'Réessayer',
            selectLabel: 'Sélectionner l’installateur',
            details: '{name} · {size}',
            downloadSelected: 'Télécharger l’installateur sélectionné',
            stableRelease: 'Version stable sur GitHub',
            nightly: {
                title: 'Versions Nightly',
                hint: 'Ces versions de test peuvent contenir des erreurs. Pour un usage quotidien, préférez la version proposée ci-dessus.',
                androidHint: 'Sur Android, il faut attendre une version stable plus récente pour pouvoir la réinstaller.',
                all: 'Tous les téléchargements et notes de la version Nightly sur GitHub',
            },
            noArtifacts: 'Aucun artefact d’installateur trouvé dans la dernière version.',
            recommended: 'Recommandé',
            mirror: 'Miroir',
            store: {
                title: 'Microsoft Store',
                detail: 'Application Windows signée par Microsoft',
                meta: 'Mises à jour automatiques via le Store',
                ariaLabel: 'Obtenir EVB Viewer sur le Microsoft Store',
            },
            chromeStore: {
                title: 'Chrome Web Store',
                detail: 'Visionneuse PDF et DjVu pour Chrome',
                meta: 'Mises à jour automatiques via le Web Store',
                ariaLabel: 'Obtenir EVB Viewer sur le Chrome Web Store',
            },
            packageSize: '{package} · {size}',
            android: {
                verify: 'Installer et vérifier l’APK',
                certificate: 'Certificat de signature (SHA-256)',
                copy: 'Copier',
                copied: 'Copié',
            },
            platformHint: {
                android: 'Pour les téléphones et tablettes ARM64 sous Android 10 ou version ultérieure.',
                macos: 'Pour les Macs avec Apple Silicon (puces de la série M) sous macOS 14 ou version ultérieure.',
                windows:
                    'Pour Windows 10 (version 1803 ou ultérieure) et Windows 11. La plupart des PC Windows utilisent Intel / AMD 64-bit ; choisissez ARM64 pour les appareils Snapdragon ou ARM.',
                linux: 'Paquets DEB pour Ubuntu 22.04, Debian 12 ou plus récent et leurs dérivées.',
                chrome: 'Remplace la visionneuse PDF de Chrome et ouvre directement les liens DjVu dans Chrome 128+ et les navigateurs Chromium.',
                default: 'Choisissez le build qui correspond à votre système d’exploitation et à votre processeur.',
            },
            arch: {
                appleSilicon: 'Apple Silicon',
                x64: 'Intel / AMD 64-bit',
                arm64: 'ARM64',
                universal: 'Universel',
            },
            package: {
                deb: 'Paquet DEB',
                dmg: 'Installateur DMG',
                exe: 'Installateur EXE',
            },
            detail: {
                androidArm64: 'Android 10 et plus · ARM64',
                linuxDeb: 'Paquet Ubuntu/Debian',
                macosArm64: 'Pour les Macs à puce M',
                windowsArm64: 'Pour les PC Snapdragon et ARM',
                windowsX64: 'Pour la plupart des PC Intel/AMD',
            },
        },
        features: {
            title: "Ce qu'il fait",
            items: {
                cleanup: {
                    title: 'Nettoyage des scans',
                    text: 'Redressement, suppression des taches, binarisation, recadrage et séparation des doubles pages par un moteur natif, avec une comparaison avant/après pour chaque page.',
                },
                ocr: {
                    title: 'Reconnaissance de texte dans plus de 30 langues',
                    text: 'La reconnaissance optique de caractères (OCR) permet de rechercher et de copier du texte dans les pages numérisées.',
                },
                search: {
                    title: 'Recherche et navigation',
                    text: "Cherchez dans le texte reconnu sur toutes les pages, passez d'une occurrence à l'autre et naviguez avec les miniatures, les signets, les onglets et la vue partagée.",
                },
                annotate: {
                    title: 'Annotations dans le fichier',
                    text: 'Surlignez, soulignez, barrez, dessinez et ajoutez des notes. Les annotations sont enregistrées dans le PDF lui-même.',
                },
                pages: {
                    title: 'Travail sur les pages',
                    text: 'Supprimez, extrayez, réorganisez, faites pivoter et recadrez des pages, ou combinez PDF, fichiers DjVu et images en un seul PDF.',
                },
                export: {
                    title: 'Export',
                    text: 'Enregistrez le document au format PDF, les pages en PNG, JPG ou TIFF et le texte en DOCX.',
                },
            },
        },
        audience: {
            title: 'Pour qui',
            items: {
                archives: {
                    title: 'Archives et bibliothèques',
                    text: 'Transformez des lots de scans bruts en PDF propres et recherchables, prêts à cataloguer et à partager.',
                },
                scholars: {
                    title: 'Historiens et philologues',
                    text: "Cherchez dans d'anciennes éditions dans leur langue d'origine et gardez vos notes sur la page.",
                },
                students: {
                    title: 'Étudiants et chercheurs',
                    text: 'Rassemblez vos sources, surlignez des passages et exportez les pages que vous citez.',
                },
                personal: {
                    title: 'Bibliothèques de scans personnelles',
                    text: 'Nettoyez chez vous des livres numérisés et des fichiers DjVu, hors ligne, sans rien téléverser.',
                },
            },
        },
        faq: {
            title: 'Questions',
            items: {
                free: {
                    question: 'Est-ce gratuit ?',
                    answer: 'Oui. EVB Viewer est gratuit et open source sous licence MIT, sans publicité, compte ni abonnement.',
                },
                files: {
                    question: 'Mes documents sont-ils envoyés quelque part ?',
                    answer: 'EVB Viewer traite les fichiers sur votre appareil. Si vous utilisez l’assistant IA, celui-ci peut transmettre des extraits du document au fournisseur que vous avez choisi.',
                },
                languages: {
                    question: "Quelles langues l'OCR reconnaît-il ?",
                    answer: 'Plus de 30, dont le français, l’anglais, l’allemand, le russe, le grec, l’hébreu, l’arabe et le syriaque. Chaque modèle de langue est téléchargé une seule fois, à la première utilisation, puis fonctionne hors ligne.',
                },
                formats: {
                    question: 'Quels fichiers ouvre-t-il ?',
                    answer: 'PDF, DjVu, PNG, JPEG, TIFF, BMP, WebP et GIF. Vous pouvez en combiner plusieurs en un seul PDF.',
                },
                browser: {
                    question: "Puis-je l'utiliser sans rien installer ?",
                    answer: 'Oui, sur {webAppUrl}. L’application web ouvre des PDF, des fichiers DjVu et des images locaux, fait l’OCR dans les mêmes langues que l’application de bureau et modifie, enregistre, combine et optimise aussi les gros documents. Le nettoyage du scan ouvre un nouveau PDF sans modifier le fichier d’origine.',
                },
                chromeExtension: {
                    question: 'Existe-t-il une extension Chrome ?',
                    answer: 'Oui, sur le Chrome Web Store. Elle remplace la visionneuse PDF intégrée de Chrome et ouvre directement les liens PDF et DjVu dans EVB Viewer avec recherche, annotations, édition de pages, OCR et nettoyage des scans, en gardant tout localement dans votre navigateur. Activez « Autoriser l’accès aux URL de fichier » dans les réglages de l’extension Chrome pour ouvrir aussi les fichiers locaux.',
                },
                assistant: {
                    question: "Utilise-t-il l'IA ?",
                    answer: "EVB Assistant est optionnel et désactivé par défaut. Si vous l'activez, il utilise votre propre compte Codex, Claude ou Pi et peut exposer un serveur MCP local ; le nettoyage des scans, l'OCR, la recherche et l'export ne l'utilisent jamais.",
                },
            },
        },
        entryPoints: {
            heading: 'Quelle version choisir ?',
            description:
                'Commencez dans l’application web pour les fichiers locaux rapides, ajoutez l’extension Chrome pour ouvrir les liens PDF et DjVu directement dans Chrome, ou installez l’application de bureau pour l’intégration native au système et les tâches plus lourdes.',
            web: {
                title: 'Application web',
                description:
                    'Idéale pour ouvrir immédiatement des PDF locaux, des fichiers DjVu et des images courantes, puis relire, annoter et exporter sans rien installer.',
                point1: 'Ouverture de PDF, de fichiers DjVu et d’images',
                point2: 'Rien à installer ni à mettre à jour',
                point3: 'Nettoyage des scans, reconnaissance de texte et modification des pages',
                action: 'Ouvrir l’application web',
            },
            chromeExtension: {
                title: 'Extension Chrome',
                description:
                    'Idéale lorsque vous ouvrez des liens PDF et DjVu dans Chrome et souhaitez remplacer la visionneuse intégrée par EVB Viewer.',
                point1: 'Remplace la visionneuse PDF de Chrome et ouvre les liens DjVu',
                point2: 'Exécute localement recherche, annotations, édition de pages, OCR et nettoyage des scans',
                point3: 'Accès facultatif aux fichiers locaux et à la navigation privée dans les réglages Chrome',
                action: 'Installer depuis le Chrome Web Store',
            },
            desktop: {
                title: 'Application de bureau',
                description:
                    'Privilégiez l’application de bureau pour les fichiers volumineux, par exemple pour réunir de nombreux documents dans un seul PDF.',
                point1: 'Nettoyage des numérisations avant l’OCR',
                point2: 'Gros travaux de fusion et d’export',
                point3: 'Dialogues de bureau natifs et intégration au système',
                action: 'Voir les builds bureau',
            },
        },
        explore: {
            heading: 'Explorer le produit en contexte',
            description:
                'Utilisez les pages détaillées pour comparer les fonctionnalités navigateur et bureau, et consulter un guide utilisateur pratique.',
            featuresPage: 'Ouvrir la page complète des fonctionnalités',
            docsPage: 'Ouvrir toute la documentation',
        },
    },
    features: {
        seo: {
            title: 'Fonctionnalités EVB Viewer pour navigateur et bureau',
            ogTitle: 'Aperçu des fonctionnalités d’EVB Viewer',
            ogDescription:
                'Nettoyez vos scans, reconnaissez le texte et modifiez vos PDF. Comparez les fonctions du navigateur et de l’application de bureau.',
        },
        hero: {
            badge: 'Nettoyage natif des scans et OCR',
            title: 'Nettoyez les scans bruts, puis recherchez et annotez le PDF',
            subtitle:
                'Redressez les pages, éliminez les taches et séparez les doubles pages. La reconnaissance de texte fonctionne dans plus de 30 langues, dans le navigateur comme dans l’application de bureau.',
        },
        capabilities: {
            heading: 'Capacités principales de l’espace de travail',
            description:
                'Lisez, relisez, annotez, réorganisez et exportez des documents dans un seul espace de travail, puis choisissez l’environnement adapté à la tâche.',
        },
        cards: {
            pdfDjvu: {
                title: 'PDF, images et DjVu là où c’est pertinent',
                description:
                    'Les flux du navigateur ouvrent des PDF locaux, des fichiers DjVu et des images courantes. L’application de bureau évite les limites mémoire du navigateur pour les travaux plus lourds.',
            },
            ocr: {
                title: 'Rechercher dans un document numérisé',
                description:
                    'Le texte est reconnu sur votre appareil. Enregistrez le PDF pour pouvoir y rechercher des mots à sa prochaine ouverture.',
            },
            annotations: {
                title: 'Outils d’annotation avancés',
                description: 'Surlignez, soulignez, barrez, dessinez, placez des notes et gardez le travail de relecture dans le fichier.',
            },
            pages: {
                title: 'Opérations sur les pages',
                description:
                    'Supprimez, extrayez, réordonnez, faites pivoter, rognez et capturez des pages. Les fusions navigateur sont limitées par la mémoire ; le bureau convient mieux aux gros lots.',
            },
            workspace: {
                title: 'Gestion de l’espace de travail',
                description:
                    'Utilisez des onglets, des dispositions fractionnées, des signets, la recherche et des panneaux latéraux ciblés au lieu de passer d’un outil à l’autre.',
            },
            exports: {
                title: 'Multiples destinations d’export',
                description:
                    'Exportez en PDF, PNG, JPG, TIFF et DOCX depuis le même espace de travail qui a géré la relecture et les modifications.',
            },
        },
        workflow: {
            heading: 'Comment le produit s’insère dans le travail réel',
            description:
                'Une session EVB Viewer typique commence par un travail rapide dans le navigateur et passe au bureau pour les travaux plus lourds.',
            load: {
                title: 'Commencer dans le navigateur',
                body: 'Ouvrez immédiatement un PDF local, un fichier DjVu ou une image quand une installation ralentirait la tâche.',
            },
            review: {
                title: 'Relire et annoter',
                body: 'Recherchez, commentez, surlignez, comparez et réorganisez les pages sans quitter l’espace de travail.',
            },
            edit: {
                title: 'Passer à l’application de bureau pour les gros travaux',
                body: 'Installez l’application de bureau pour l’intégration native au système et les gros travaux de fusion/export.',
            },
            export: {
                title: 'Exporter le résultat',
                body: 'Enregistrez le résultat dans le format dont le flux a besoin au lieu de reconstruire le document ailleurs.',
            },
        },
        platforms: {
            heading: 'Configuration système requise',
            description: 'Vérifiez quelle version convient à votre appareil et comment l’installer.',
            colOs: 'Plateforme',
            colArch: 'Configuration requise',
            colInstallers: 'Installation',
            web: 'Application web',
            webArch: 'Chrome ou Edge 128+, Firefox 115+, Safari 17.4+',
            webInstallers: 'Aucune installation',
            unsupportedNote:
                'L’application de bureau ne fonctionne pas sous Windows 7, 8 ou 8.1 ni sur les Mac Intel. Sous Windows 7, 8 et 8.1, utilisez l’application web dans Firefox 115 ESR. Dans les navigateurs sans accès au système de fichiers, comme Firefox et Safari, l’enregistrement télécharge une copie.',
            chrome: 'Chrome',
            chromeExtension: 'Extension Chrome',
            chromeArch: 'Chrome 128+ et navigateurs Chromium',
            chromeInstallers: 'Chrome Web Store',
            macOs: 'macOS',
            macArch: 'macOS 14 ou version ultérieure, Apple Silicon',
            macInstallers: 'DMG signé, mises à jour dans l’application',
            windows: 'Windows',
            winArch: 'Windows 10 (version 1803 ou ultérieure) ou Windows 11, x64 ou ARM64',
            winInstallers: 'Installateur NSIS EXE, mises à jour dans l’application',
            linux: 'Linux',
            linuxArch: 'glibc 2.35 ou version ultérieure (Ubuntu 22.04, Debian 12 ou plus récent), x64 ou ARM64',
            android: 'Android',
            androidArch: 'Android 10 ou version ultérieure, ARM64',
            androidInstallers: 'APK signé, mises à jour dans l’application',
            linuxInstallers: 'DEB, mises à jour dans l’application sur les installations prises en charge',
        },
    },
    docs: {
        seo: {
            title: 'Documentation EVB Viewer pour les flux navigateur et bureau',
            ogTitle: 'Guide utilisateur EVB Viewer',
            ogDescription:
                'Découvrez comment ouvrir un fichier, nettoyer les pages numérisées et reconnaître le texte dans le navigateur ou l’application de bureau.',
        },
        hero: {
            title: 'Guides pour les applications navigateur et bureau',
            subtitle:
                'Commencez avec l’application web pour un travail rapide sur PDF, DjVu et images locaux, OCR compris, puis passez à l’application de bureau pour l’intégration native au système ou les gros travaux de fusion/export.',
        },
        guideCardAction: 'Aller à la section',
        browserQuickstart: {
            heading: 'Démarrage rapide navigateur',
            intro: 'Utilisez l’application web quand le travail commence par un PDF local, un fichier DjVu ou une image courante et que vous voulez avancer tout de suite.',
            li1: 'Ouvrez un PDF, un fichier DjVu ou une image compatible directement dans l’espace de travail du navigateur.',
            li2: 'Utilisez la recherche, les notes, les surlignages, la réorganisation des pages, le recadrage, l’OCR et l’export sans installer l’application de bureau. Gardez les très grands lots de fusion pour le bureau.',
            li3: 'Les flux navigateur conviennent mieux aux fichiers légers, aux boucles de relecture rapides et aux lots de fusion limités.',
            li4: 'L’OCR dans le navigateur lit les mêmes langues que l’application de bureau. Vous pouvez nettoyer les scans dans le navigateur avant de lancer l’OCR.',
        },
        chromeExtension: {
            heading: 'Extension Chrome',
            intro: 'Installez EVB Viewer depuis le Chrome Web Store pour remplacer la visionneuse PDF intégrée de Chrome et ouvrir directement les liens PDF et DjVu dans l’espace de travail d’EVB Viewer.',
            li1: 'Ouvre les liens web vers des fichiers PDF et DjVu dans EVB Viewer tout en conservant l’adresse du document dans la barre d’URL de Chrome.',
            li2: 'Exécute localement la recherche, les annotations, l’édition de pages, l’OCR, le nettoyage des scans et la conversion DjVu vers PDF dans le stockage de l’extension.',
            li3: 'Utilisez « Ouvrir dans Chrome » pendant le chargement d’un fichier pour rendre l’onglet à Chrome, ou enregistrez une copie dans votre dossier Téléchargements depuis la barre d’état.',
            li4: 'Pour ouvrir des fichiers locaux depuis le disque, accédez à {extensionsUrl}, ouvrez les détails d’EVB Viewer et activez {allowFileUrls}. Activez {allowIncognito} pour l’utiliser en navigation privée.',
            allowFileUrlsLabel: 'Autoriser l’accès aux URL de fichier',
            allowIncognitoLabel: 'Autoriser en navigation privée',
            action: 'Installer depuis le Chrome Web Store',
        },
        bookmarks: {
            title: 'Sur cette page',
            browserQuickstart: 'Démarrage rapide navigateur',
            chromeExtension: 'Extension Chrome',
            repository: 'Dépôt',
            workspaceOverview: 'Aperçu de l’espace de travail',
            unsignedInstallation: 'Installation',
            openAndCombine: 'Ouvrir et combiner des fichiers',
            tabsAndSplits: 'Onglets et éditeur fractionné',
            windowManagement: 'Gestion des fenêtres',
            pagesPanel: 'Panneau Pages et ordre',
            annotationsNotes: 'Annotations et notes',
            bookmarksPanel: 'Panneau Signets',
            searchNavigation: 'Recherche et navigation',
            ocrExport: 'OCR et exports',
            menusShortcuts: 'Menus et raccourcis',
            accessibility: 'Lecteurs d’écran et accès clavier',
            license: 'Licence',
        },
        workspace: {
            heading: 'Aperçu de l’espace de travail',
            intro: 'Dans le navigateur comme dans l’application de bureau, vous pouvez ouvrir des fichiers PDF et DjVu ou des images, nettoyer les pages numérisées et reconnaître le texte.',
            li1: 'En haut : barre d’onglets pour ouvrir, réordonner, fractionner et déplacer les onglets.',
            li2: 'Sous les onglets : barre d’outils pour enregistrer, imprimer, annuler/rétablir, zoomer, mode sélection/main, annotations, Scan et OCR, Rechercher, Plus d’outils et Réglages.',
            li3: 'Au centre : visionneuse de documents avec mise en page page unique ou pages en vis-à-vis.',
            li4: 'Barre latérale gauche : panneaux annotations, pages, signets et recherche.',
            li5: 'Barre d’état inférieure : chemin du fichier, taille du fichier, zoom, état d’enregistrement et « Afficher dans le dossier ».',
        },
        unsigned: {
            heading: 'Installer les builds bureau',
            intro: 'Téléchargez la version adaptée à votre ordinateur depuis le site d’EVB Viewer ou la page officielle des versions sur GitHub.',
            li1: 'Installez toujours les fichiers publiés dans les versions de {repo}.',
            li2: 'Windows SmartScreen peut afficher un avertissement pour l’installateur EXE autonome ; suivez les étapes Windows ci-dessous le cas échéant.',
            macosHeading: 'macOS (DMG) :',
            macosLi1: 'Ouvrez le DMG et faites glisser EVB Viewer dans Applications.',
            macosLi2:
                'Les builds macOS sont signés avec un certificat Developer ID et notariés par Apple. Lancez EVB Viewer depuis Applications. Si vous ne pouvez pas mettre à jour cette copie, demandez à un administrateur ou installez une copie dans le dossier Applications de votre dossier personnel.',
            windowsHeading: 'Windows (EXE) :',
            windowsLi1: 'Lancez l’installateur EXE depuis Téléchargements.',
            windowsLi2: 'Si SmartScreen apparaît, cliquez sur {moreInfo}, puis sur {runAnyway}.',
            windowsLi3:
                'Terminez l’installation, puis démarrez EVB Viewer depuis le menu Démarrer ou le raccourci du bureau. Les futures mises à jour s’installent dans l’application.',
            androidHeading: 'Installation sur Android',
            androidSource:
                'Téléchargez l’APK signé sur la page de téléchargement d’EVB Viewer. L’application n’est pas distribuée sur Google Play.',
            androidVerify:
                'Utilisez AppVerifier ou exécutez {command} et comparez l’empreinte SHA-256 du certificat de signature à celle de la page de téléchargement.',
            androidInstall:
                'Autorisez votre navigateur à installer des applications inconnues, ouvrez l’APK et touchez Installer. Vous pourrez ensuite retirer cette autorisation.',
            androidUpdates: 'Vous recevrez les prochaines mises à jour dans l’application.',
            androidOcr: 'Les modèles de reconnaissance de texte sont téléchargés à la première utilisation de chaque langue.',
            linuxHeading: 'Linux (DEB) :',
            linuxLi1:
                'Enregistrez votre travail et fermez EVB Viewer ainsi que tout assistant qui l’utilise avant d’installer. Installez le fichier DEB avec votre gestionnaire de paquets ou par double-clic dans votre logithèque.',
            linuxLi2: 'Dans le dossier de téléchargement, exécutez {command} avec le nom du fichier .deb téléchargé.',
            linuxLi3:
                'Après installation, lancez EVB Viewer depuis le lanceur d’applications de votre bureau. Les installations DEB prises en charge avec polkit et systemd reçoivent les mises à jour dans l’application ; sinon l’application propose un téléchargement manuel.',
        },
        commands: {
            openFile: 'Fichier → Ouvrir un fichier...',
            openRecent: 'Ouvrir un fichier récent',
            convertToPdf: 'Convertir en PDF...',
            exportDocx: 'Exporter un document Word…',
            exportImages: 'Exporter des images',
            exportMultiPageTiff: 'Exporter en TIFF multipage',
            captureRegion: 'Capturer une zone',
        },
        openCombine: {
            heading: 'Ouvrir et combiner des fichiers',
            intro: 'Utilisez {menuPath} pour ouvrir les fichiers pris en charge. Les flux navigateur couvrent les PDF, fichiers DjVu et images courantes ; le bureau est plus adapté au nettoyage des numérisations et aux grandes fusions.',
            li1: 'Les types de fichiers pris en charge incluent PDF, DjVu, PNG, JPG/JPEG, TIFF, BMP, WEBP et GIF.',
            li2: 'Vous pouvez sélectionner plusieurs PDF, fichiers DjVu ou images à la fois. La fusion navigateur est limitée par la mémoire ; utilisez le bureau pour les lots plus importants.',
            li3: 'Sur ordinateur, un fichier unique conserve son nom avec .pdf et un PDF combiné s’ouvre sans être enregistré ; Enregistrer sous propose un nom tel que {example} à côté du premier fichier sélectionné.',
            li4: 'Si un document est déjà ouvert, la sortie combinée s’ouvre dans un nouvel onglet afin que le travail en cours reste intact.',
            li5: '{openRecent} conserve l’historique et inclut une commande pour effacer les fichiers récents.',
            convertIntro:
                'Ouvrez un fichier DjVu. Cliquez sur {menuPath} au-dessus de la première page et choisissez les options de conversion.',
        },
        tabsSplits: {
            heading: 'Onglets et éditeur fractionné',
            intro: 'Les onglets prennent en charge le réordonnancement par glisser-déposer, la fermeture au clic milieu, les indicateurs non enregistrés et les actions contextuelles.',
            li1: 'Faites un clic droit sur l’onglet du PDF → Diviser à droite. Les deux volets affichent le même fichier.',
            li2: 'Faites défiler le volet de droite. Le volet de gauche ne bouge pas.',
            li3: 'Les volets fractionnés incluent un séparateur déplaçable pour rééquilibrer l’espace de mise en page.',
            li4: 'Fermez l’onglet de droite avec ×. L’onglet d’origine reste ouvert.',
        },
        windowMgmt: {
            heading: 'Gestion des fenêtres',
            intro: 'EVB Viewer peut déplacer des onglets entre fenêtres natives et fusionner des espaces de travail entiers.',
            li1: '{menuPath} détache l’onglet courant.',
            li2: '{menuPath} transfère l’onglet vers une autre fenêtre EVB Viewer ouverte.',
            li3: '{menuPath} déplace tous les onglets vers une fenêtre cible sélectionnée.',
            li4: 'Lorsqu’un transfert vide une fenêtre source, cette fenêtre se ferme automatiquement.',
            li5: 'Le menu contextuel d’onglet inclut des commandes de déplacement par onglet vers une autre fenêtre.',
        },
        pagesPanel: {
            heading: 'Panneau Pages et ordre',
            li1: 'Cliquez sur une vignette pour aller à une page.',
            li2: 'Utilisez {shift} + clic pour une sélection de plage et {cmdCtrl} + clic pour basculer la sélection multiple.',
            li3: 'La barre d’outils de sélection permet de pivoter, extraire vers un nouveau PDF, exporter des pages, supprimer et désélectionner rapidement.',
            li4: 'Faites un clic droit sur les vignettes sélectionnées pour les actions contextuelles de page : insérer avant/après, tout sélectionner, inverser la sélection.',
            li5: 'Faites glisser les vignettes pour réordonner les pages.',
            li6: 'Déposez des fichiers externes entre les vignettes pour insérer des pages directement dans le document.',
        },
        annotations: {
            heading: 'Annotations et notes',
            intro: 'Le panneau d’annotations fournit des outils de création, des contrôles de style et la gestion des notes.',
            li1: 'Les outils incluent texte libre, dessin à main levée, note adhésive, surlignage, soulignement, ligne ondulée, barré, rectangle, cercle, ligne et flèche. Le mode tablette graphique garde les outils actifs avec une épaisseur fixe (sans sensibilité à la pression du stylet).',
            li2: 'L’éditeur de style contrôle la couleur de l’outil, le contour/remplissage, l’épaisseur et la taille du texte lorsque pertinent.',
            li3: 'Les notes adhésives peuvent être créées depuis le texte sélectionné ou placées à n’importe quelle position sur une page.',
            li4: 'La liste des notes prend en charge le filtrage, le focus rapide, la copie du texte et les actions de suppression.',
            li5: 'Un double-clic sur une note ouvre sa fenêtre de note contextuelle pour une édition ciblée.',
        },
        bookmarksPanelSection: {
            heading: 'Panneau Signets',
            li1: 'Modes d’affichage : niveau supérieur uniquement, entièrement développé ou chemin actuel développé.',
            li2: 'Le mode édition permet la création de signets, le renommage, l’insertion de frères/enfants et la suppression.',
            li3: 'Les actions contextuelles de signet incluent gras, italique et couleur de texte personnalisée.',
            li4: 'La plage de style permet de définir un style sur un signet de départ et de l’appliquer à une plage contiguë.',
            li5: 'Sur ordinateur, activez Modifier les signets et faites glisser la poignée à six points pour réordonner ou imbriquer les signets.',
        },
        search: {
            heading: 'Recherche et navigation',
            li1: 'Appuyez sur {shortcut} pour aller à l’onglet de recherche de la barre latérale.',
            li2: 'La recherche parcourt les pages et affiche la progression pendant l’indexation des gros documents.',
            li3: 'Utilisez {enter} pour le résultat suivant et {shiftEnter} pour le précédent.',
            li4: 'Cliquez sur n’importe quel résultat pour aller directement à cette occurrence dans le document.',
            li5: 'La liste déroulante de page contrôle les sauts rapides et fonctionne avec les libellés de page personnalisés.',
        },
        ocrExport: {
            heading: 'OCR et exports',
            intro: 'Nettoyez d’abord les pages numérisées, puis lancez la reconnaissance de texte. Les deux fonctions sont disponibles dans le navigateur, l’extension Chrome et l’application de bureau.',
            li1: 'La fenêtre OCR prend en charge les modes toutes les pages, page courante ou plage personnalisée.',
            li2: 'Recherchez une langue par nom ou code ; le sélecteur les regroupe sous Sélectionnées, Installées et Disponibles au téléchargement.',
            li3: 'Vous pouvez annuler un OCR en cours et suivre la progression page par page.',
            li4: 'Une fois l’OCR terminé, le document est recherchable et prêt pour l’export texte.',
            li5: '{command} est disponible depuis le menu Fichier, Plus d’outils, Réviser le texte et la boîte de dialogue OCR après la reconnaissance.',
            li6: '{exportImages} et {exportTiff} proposent la sélection de portée des pages (toutes/courante/plage/sélectionnées).',
            li7: '{captureRegion} copie une région sélectionnée dans le presse-papiers ; appuyez sur {esc} pour annuler le mode capture.',
        },
        menusShortcuts: {
            heading: 'Menus et raccourcis',
            menuCol: 'Menu',
            menuActionsCol: 'Ce qu’il contrôle',
            actionCol: 'Action',
            shortcutCol: 'Raccourci',
            menuFile: 'Fichier',
            menuFileActions:
                'Ouvrir un fichier, Ouvrir récent, Combiner des fichiers en PDF, Enregistrer, Enregistrer sous, Imprimer, Exporter en PDF… (bureau), Exporter un document Word/Images/TIFF, maintenance PDF, Nouvel onglet, Rouvrir l’onglet fermé, Fermer l’onglet',
            menuActions: 'Édition',
            menuActionsActions:
                'Annuler, Rétablir, Couper, Copier, Copier en paragraphes, Coller, Tout sélectionner, Rechercher / Occurrence suivante / Occurrence précédente',
            menuPages: 'Pages',
            menuPagesActions:
                'Supprimer, extraire, pivoter, insérer, Insérer une page vierge (bureau), recadrer, uniformiser la taille des pages et numéroter les pages',
            menuView: 'Affichage',
            menuViewActions:
                'Zoom, mise en page, Pages de droite à gauche (bureau), faire pivoter la vue, navigation de pages, Main/Sélection de texte, Capturer une zone, Barre latérale, Plein écran, fractionner et agrandir les volets, Mode tablette graphique, Nouveau tableau blanc',
            menuAnnotate: 'Annoter',
            menuAnnotateActions:
                'Panneau Annotations (surligner, souligner, barrer, ligne ondulée, texte, dessiner, formes), Ajouter une note, Insérer une image depuis un fichier, Coller une image depuis le presse-papiers',
            menuScanOcr: 'Scan et OCR',
            menuScanOcrActions: 'Nettoyer le scan, Reconnaître le texte (OCR), Réviser le texte',
            menuWindow: 'Fenêtre',
            menuWindowActions: 'Déplacer un onglet vers une nouvelle fenêtre ou une fenêtre existante, ou fusionner des fenêtres',
            menuHelp: 'Aide',
            menuHelpActions:
                'Guide utilisateur, Raccourcis clavier, Signaler un problème, Dépannage (Gestionnaire de tâches et journaux), Remerciements, ainsi que Rechercher des mises à jour et À propos d’EVB Viewer (Windows/Linux)',
            shortcutOpenFile: 'Ouvrir un fichier',
            shortcutSave: 'Enregistrer',
            shortcutSaveAs: 'Enregistrer sous',
            shortcutExportDocx: 'Exporter un document Word',
            shortcutNewTab: 'Nouvel onglet',
            shortcutCloseTab: 'Fermer l’onglet',
            shortcutUndo: 'Annuler',
            shortcutRedo: 'Rétablir',
            shortcutZoomIn: 'Zoom avant',
            shortcutZoomOut: 'Zoom arrière',
            shortcutActualSize: 'Taille réelle',
            shortcutFitWidth: 'Ajuster à la largeur',
            shortcutFitHeight: 'Ajuster à la hauteur',
            shortcutSplitEditor: 'Nouveau panneau à droite',
            shortcutFind: 'Rechercher dans le document',
            shortcutCycleTabs: 'Parcourir les onglets',
            contextMenuNote:
                'La plupart des contrôles d’édition et de mise en page sont disponibles depuis les menus et les menus contextuels d’onglet/page.',
            repoNote: 'Pour les bugs et demandes de fonctionnalités, consultez le dépôt du projet.',
        },
        accessibility: {
            heading: 'Lecteurs d’écran et accès clavier',
            intro: 'L’application de bureau expose ses menus, sa barre d’outils, sa barre latérale, ses Réglages, ses boîtes de dialogue et les pages PDF visibles aux lecteurs d’écran du système (VoiceOver sur macOS, Narrateur et NVDA sur Windows, Orca sur Linux).',
            li1: 'Les PDF balisés exposent titres, liens, figures avec texte alternatif et blocs de texte ; les PDF non balisés exposent le texte dans l’ordre de lecture, et les annotations de la page sont exposées après le texte de la page ainsi que dans le panneau Annotations.',
            li2: 'Vous pouvez sélectionner le texte disponible avec un lecteur d’écran. Les scans contenant uniquement des images nécessitent d’abord l’OCR. Dans Nettoyage des scans, placez le focus sur une poignée et utilisez les touches fléchées. Maintenez Maj enfoncée pour la déplacer davantage.',
            li3: 'Les vérifications automatisées de l’arbre d’accessibilité réussissent ; les essais vocaux en conditions réelles avec VoiceOver, Narrateur, NVDA et Orca sont encore en cours.',
        },
        license: {
            heading: 'Licence',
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
