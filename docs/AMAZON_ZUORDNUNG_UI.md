# Amazon-Abbuchungen zuordnen

Verbindet die Bestellungen eines Amazon-Kontos mit den Abbuchungen auf Bankkonto oder Karte.
Kern: `girocrab-core/src/importers/amazon_links.rs`. Ansicht: `AmazonLinksSheet`.

## Was beim Zuordnen passiert

- Die Abbuchung wird nach den Artikeln aufgeteilt. Jeder Teil trägt Titel und Kategorie des Artikels.
  Bei nur einem Artikel bekommt sie dessen Kategorie ohne Aufteilung.
- Ein Rabatt der Bestellung senkt die Beträge der Artikel anteilig und wird keine eigene Einnahme.
- Eine Erstattung bekommt die Kategorie ihres Artikels oder der importierten Gegenbuchung. Ist keine bekannt, bleibt sie neutral.
- Kennt ein Import nicht alle Artikel, steht der fehlende Betrag als „Rest der Bestellung“ da, mit der Kategorie
  einer gleich hohen Erstattung, sonst ohne. Der nächste Abruf liest solche Bestellungen einmal erneut, auch wenn sie alt sind,
  und trägt die Artikel bei der Abbuchung nach. Eine Kategorie oder Aufteilung von Hand bleibt dabei stehen.
- Kam ein Kauf ganz zurück und hat kein Artikel eine Kategorie, zählen Abbuchung und Erstattung gleich: beide in der Kategorie
  der Erstattung, sonst beide neutral.
- Steht dieselbe Erstattung im Import doppelt, gilt sie als eine. Kommt eine Erstattung erst nach der Zuordnung ins
  Bestellkonto, wird sie beim nächsten Abruf neutral. Gelöschte Kategorien kommen nicht zurück.
- Eine leere Notiz der Abbuchung bekommt Artikel und Bestellnummer.
- Die Buchungen der Bestellung im Bestellkonto bekommen die neutrale Kategorie, die vorher die Abbuchung hatte.
  Die Kategoriesummen bleiben dadurch gleich, und das Budget rechnet mit der Abbuchung.
- Eine von Hand gewählte Konsumkategorie oder Aufteilung der Abbuchung bleibt unverändert.
- „Lösen“ stellt Kategorien, Aufteilung und Notiz von vorher wieder her.

## Wie zugeordnet wird

Grundlage ist die Zahlungsübersicht von Amazon (Tag, Betrag, Bestellnummern je Abbuchung). Fehlt sie,
zählen Bestellsumme und Bestelltag. Betrag und Zeitfenster müssen in beide Richtungen eindeutig sein;
sonst bleibt die Abbuchung offen. Zahlungen aus Guthaben und Gutscheinen haben keine Abbuchung.

## Aufbau

Das Fenster öffnet sich nach einem Bestellabruf mit neuen Treffern und über
Konten › „Amazon-Abbuchungen zuordnen …“.

- **Eindeutig:** Treffer mit Artikeln, Kategorien und Beträgen, einzeln abwählbar. „Zuordnen“ übernimmt die gewählten.
  Danach ordnet jeder Abruf neue eindeutige Treffer selbst zu.
- **Offen:** Abbuchungen ohne eindeutige Bestellung, mit bis zu sechs möglichen Bestellungen zur Auswahl.
- **Zugeordnet:** auf Wunsch eingeblendet, je Zeile „Lösen“.

Titel, Notizen und Kontonamen sind `.sensitive()`, Beträge `.sensitive(.amounts)`, Kategorien `.sensitive(.categoryNames)`.
