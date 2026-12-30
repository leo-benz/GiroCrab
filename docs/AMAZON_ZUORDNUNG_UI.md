# Amazon-Abbuchungen zuordnen

Verbindet die Bestellungen eines Amazon-Kontos mit den Abbuchungen auf Bankkonto oder Karte.
Kern: `girocrab-core/src/importers/amazon_links.rs`. Ansicht: `AmazonLinksSheet`.

## Was beim Zuordnen passiert

Jeder Kauf zählt genau einmal. Welche Seite zählt, hängt vom Bestellkonto ab:

**Mit Gegenbuchung** („Amazon contra …“) zählt die Bestellung, sofern das Konto in die Summen eingeht:

- Die Artikel im Bestellkonto sind die Ausgabe und behalten ihre Kategorien. Abbuchung und Gegenbuchung bekommen die
  neutrale Kategorie: Sie sind die beiden Seiten der Umbuchung. Kategorien vergibt man also am Artikel.
- Eine Kategorie, die nur die Abbuchung hat, wandert zum Artikel, auch eine später dort vergebene (beim nächsten Abruf).
- Es zählt der volle Preis am Bestelltag, auch wenn ein Teil mit Guthaben bezahlt war. Ein Rabatt bekommt die Kategorie
  des teuersten Artikels. Eine Erstattung zählt ebenso im Bestellkonto.
- Umfasst das Budget das Konto der Abbuchung, kommt das Bestellkonto beim ersten Mal dazu. Man kann es dort wieder abwählen.
- Verknüpfungen aus Versionen, in denen immer die Abbuchung zählte, stellt der nächste Abruf (egal welcher Bank) um. Die
  Kategorien der Abbuchung und ihrer Teile gehen dabei auf die Artikel über. Eine eigene Aufteilung der Abbuchung bleibt.

**Ohne Gegenbuchung**, oder wenn im Bestellkonto ein Artikel oder die Erstattung fehlt, zählt die Abbuchung:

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
- Die Buchungen der Bestellung im Bestellkonto bekommen die neutrale Kategorie, die vorher die Abbuchung hatte.
  Die Kategoriesummen bleiben dadurch gleich, und das Budget rechnet mit der Abbuchung.
- Eine von Hand gewählte Konsumkategorie oder Aufteilung der Abbuchung bleibt unverändert.

In beiden Fällen bekommt eine leere Notiz der Abbuchung Artikel und Bestellnummer. „Lösen“ stellt Kategorien, Aufteilung und
Notiz von vorher wieder her; eine Kategorie, die man dem Artikel seitdem gegeben hat, bleibt.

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
