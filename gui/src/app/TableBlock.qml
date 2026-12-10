pragma ComponentBehavior: Bound

import QtQuick
import RefGui

// A GFM pipe table block: delegates presentation to TableCard inside a conversation Block.
Block {
	id: block

	required property var tableHeaders
	required property var tableAlignments
	required property var tableRows
	required property var rawTableHeaders
	required property var rawTableRows

	TableCard {
		id: card
		width: block.columnWidth
		content: block.content
		tableHeaders: block.tableHeaders
		tableAlignments: block.tableAlignments
		tableRows: block.tableRows
		rawTableHeaders: block.rawTableHeaders
		rawTableRows: block.rawTableRows
		streaming: block.streaming
	}
}
