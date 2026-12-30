# Budget (Umschlagmethode)

Sidebar › **Budget** (`BudgetView`, `SidebarItem.budget`); Einstellungen in `BudgetSettingsSheet`; Berechnung im Kern
(`girocrab-core/src/envelopes.rs`). Die Karte „Monatsbudgets“ über der Buchungsliste ist davon unabhängig: Sie vergleicht
Ausgaben mit einem festen Betrag und kennt keinen Übertrag.

## Prinzip
Das Geld auf den gewählten Konten wird Monat für Monat auf Kategorien verteilt. Je Kategorie und Monat:
`Rest = Rest des Vormonats + Budgetiert + Buchungen`.

`Noch zu verteilen = nicht Verteiltes des Vormonats + Einnahmen + Überziehungen des Vormonats + Ohne Kategorie − Budgetiert`

- **Rest über 0** geht in den nächsten Monat über.
- **Rest unter 0** mindert im nächsten Monat „Noch zu verteilen“; die Kategorie beginnt wieder bei 0. Mit „Überziehung in der
  Kategorie behalten“ (Kontextmenü am Rest) bleibt der negative Rest stattdessen in der Kategorie. Die Wahl gilt ab diesem
  Monat, bis sie geändert wird.
- **Einnahmen** sind alle Kategorien, deren „Rolle in Auswertungen“ „Einkommen“ oder „Gehalt“ ist (auch geerbt). Das Budget
  hat dafür keine eigene Liste; eine geänderte Rolle wirkt sofort und für alle Monate. In den Budget-Einstellungen wird nur
  einmal für alle Einnahmen gewählt, ob das Geld im selben oder erst im nächsten Monat verteilt werden kann. Früher je
  Kategorie Eingestelltes („Je nach Kategorie“) gilt, bis dort gewählt wird. Einnahmen stehen nicht in der Tabelle.
- **Buchungen ohne Kategorie** verändern direkt „Noch zu verteilen“.
- **Obergruppen** zeigen Summen. Buchungen direkt in einer Obergruppe bekommen darunter eine eigene Zeile.

## Welche Buchungen zählen
Nur EUR-Buchungen der gewählten Konten ab dem ersten Monat, und zwar genau die, die den Kontostand bewegen
(`balances::counts_sql`), mit ihren gespeicherten Beträgen und aufgeteilt nach Teilbeträgen. Deshalb ergeben „Noch zu
verteilen“, alle Reste und zurückgehaltene Einnahmen zusammen den Kontostand. Die Verrechnung von Erstattungen (`ERSTATTUNGEN_UI.md`) wirkt
hier nicht: Eine Erstattung zählt in dem Monat, in dem sie eingeht.
Ein Bestellkonto, das in die Summen eingeht, gehört dazu: Dort stehen die Artikel, deren Abbuchung nur eine Umbuchung ist
(`AMAZON_ZUORDNUNG_UI.md`).

## Speicherung
Ein JSON-Dokument unter `envelopes.plan` in der Tabelle `settings` des verschlüsselten Tresors, keine Schemaänderung. Monate
werden nie gespeichert, sondern ab dem Startmonat berechnet; eine nachträglich zugeordnete Buchung korrigiert alle
Folgemonate. Der Plan ist in Tresor-Sicherungen enthalten.
Wird eine Kategorie mit einer anderen zusammengeführt, wandern ihre Beträge mit.

## Abgleich zwischen Geräten
Der Plan reist im Tresor-Abbild mit (`SYNC_ABGLEICH.md`) und wird in `envelopes::merge_attached` zusammengeführt:
- Jeder Betrag und jede Wahl „Überziehung behalten“ trägt einen eigenen Zeitstempel, die neuere Eingabe gewinnt. Beträge für
  verschiedene Kategorien oder Monate ergänzen sich.
- Startmonat, Startguthaben, Konten und Verfügbarkeit der Einnahmen gelten als eine Einstellung: Die neuere gewinnt als Ganzes.
  Die Rollen der Kategorien gleicht GiroCrab ohnehin ab.
- Ein auf 0 gesetzter Betrag und ein gelöschtes Budget kommen von anderen Geräten nicht zurück.
- Kategorien werden über ihre UUID zugeordnet, Konten wie beim übrigen Abgleich.
- Geräte mit einer Version ohne Budget behalten ihren Tresor, zeigen den Plan nicht und verändern ihn auf anderen Geräten nicht.

## Anzeige
- Ein bis drei Monate nebeneinander, je nach Breite (`BudgetLayout.fit`). Auf dem iPhone steht der Name über den Beträgen
  (`Fit.stacked`); das Budget wird dort über die Seitenleiste geöffnet und hat keinen eigenen Tab.
- Eingabetaste springt zur nächsten Kategorie; gespeichert wird beim Verlassen des Felds. Leeres Feld = 0, negative Beträge
  nehmen Geld wieder heraus.
- Klick auf „Ausgegeben“ zeigt die Buchungen der Kategorie im Monat (alle Konten).
- Demo: `--demo-seed --view budget` legt im Demo-Tresor ein Budget über drei Monate an.

## Nicht umgesetzt
Formeln im Betragsfeld, Oberflächen für Linux, Windows und Android.
