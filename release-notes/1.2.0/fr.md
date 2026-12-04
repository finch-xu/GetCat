## GetCat 1.2.0

### ✨ Nouveautés
- **Options de la requête** : remplacement du menu de version HTTP dans la barre d’URL par un panneau **Options de la requête** par requête permettant de choisir le protocole (Auto / HTTP/1.1 / HTTP/2 / HTTP/3), la version TLS (Auto / TLS 1.2 uniquement / TLS 1.3 uniquement), **Vérifier la sécurité de la connexion**, **Ne pas réutiliser les connexions** et **Désactiver l’échange de clés post-quantique**. Ces options sont enregistrées avec la requête, respectées par le lanceur de collection et `getcat-cli`, et prises en charge lors de l’import curl et de la génération de code.
- **HTTP/3 (QUIC)** : possibilité d’envoyer des requêtes en HTTP/3 depuis **Options de la requête** (`https://` uniquement, sans proxy, TLS 1.3 obligatoire). Lorsqu’un serveur annonce HTTP/3 via `Alt-Svc`, l’onglet **Avancé** suggère de l’essayer.
- **Chronologie de la requête** : affiche en haut du panneau de réponse la durée par phase (Préparation, DNS, TCP, TLS, Attente, Téléchargement) pour chaque redirection, avec mise à jour en direct, mise en évidence de la phase en erreur et vue cascade dépliable.
- **Diagnostic de sécurité et onglet Avancé** : consultez l’état de connexion (nouvelle ou réutilisée), l’adresse distante, le protocole, l’URL finale, la chaîne de redirections, la version TLS, la suite de chiffrement, l’échange de clés avec badge **Post-quantique** et la vérification du certificat. L’option **Vérifier la sécurité de la connexion** sonde également la prise en charge de TLS 1.2, TLS 1.3, de l’échange post-quantique et de HTTP/2.
- **En-têtes courants** : ajout d’un panneau **En-têtes courants** dans l’onglet Headers proposant 42 modèles répartis en 7 catégories, filtrables par nom, valeur d’exemple, description et mots-clés, sans masquer le tableau en cours d’édition.
- **Notes de version intégrées et vérification quotidienne** : **Paramètres → Rechercher les mises à jour** affiche les notes de version Markdown dans la langue de l’interface (compatible GitHub Releases et miroir OSS, avec mise à jour immédiate au changement de langue) et un lien direct vers la version. GetCat vérifie désormais les mises à jour toutes les 24 heures en cours d’exécution et affiche les liens vers le site officiel et le téléchargement manuel.
- **Police de l’éditeur** : recherchez et appliquez instantanément une police à chasse fixe installée sur le système dans les Paramètres, avec alignement précis du défilement virtuel et de la sélection de texte.
- **Interface Paramètres repensée et licences open source** : nouvelle présentation à deux colonnes (navigation filtrable à gauche, cartes groupées à droite) et consultation intégrée du texte complet de la licence Apache 2.0 ainsi que de la liste filtrable des **Composants tiers** (le fichier `THIRD-PARTY.md` est désormais inclus dans les paquets macOS, Linux et Windows).

### 🔄 Changements
- L’échange de clés hybride **Post-quantique** (`X25519MLKEM768`) est désormais privilégié par défaut, comme dans les navigateurs modernes (désactivable par requête dans **Options de la requête**).
- Refonte des thèmes clair et sombre avec une palette inspirée des couleurs traditionnelles chinoises, améliorant nettement le contraste de la sélection de texte et des occurrences de recherche dans l’éditeur.
- Réorganisation des onglets de réponse en **Body / Headers / Avancé** (plus **Ops** en présence d’opérations pré/post), avec des lignes clé-valeur compactes et sélectionnables adaptées à la taille de police de l’éditeur.
- Les tiroirs latéraux s’ouvrent désormais à gauche de la barre d’icônes de droite, qui reste visible et met en surbrillance l’outil actif ; changer ou fermer le comparateur de modèles annule les requêtes en cours.
- Mise à niveau vers GPUI Kit 0.12.0 et mise à jour des dépendances principales telles que `cookie` vers leurs dernières versions stables.

### 🔧 Corrections
- Correction de l’affichage en direct des flux SSE : envoi automatique de `Accept-Encoding: identity` pour les requêtes SSE (`Accept` contenant `text/event-stream` ou corps JSON contenant `"stream": true` au niveau racine sans `Accept-Encoding` explicite) afin d’éviter la mise en mémoire tampon compressée, rafraîchissement temps réel du rendu et du compteur d’octets, et ajout d’une barre de défilement avec suivi automatique du bas.

### ⚠️ Notes de rétrogradation
Les versions `1.1.x` peuvent toujours lire les fichiers enregistrés par `1.2.0`, mais l’édition et la réécriture de requêtes ou de paramètres depuis une version antérieure supprimeront les **Options de la requête** et la préférence **Police de l’éditeur**.
