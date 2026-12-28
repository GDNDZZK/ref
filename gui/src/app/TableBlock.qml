pragma ComponentBehavior: Bound

import QtQuick
import RefGui

// A GFM pipe table block: delegates presentation to TableCard inside a conversation Block.
Block {
	id: block

	required property string messageId
	required property int partIndex
	required property real timeEnd
	required property var previewContext

	required property var tableHeaders
	required property var tableAlignments
	required property var tableRows

	TableCard {
		id: card
		width: block.columnWidth
		content: block.content
		tableHeaders: block.tableHeaders
		tableAlignments: block.tableAlignments
		tableRows: block.tableRows
		streaming: block.streaming
		imageContext: block.contextForImages(block.previewContext, block.messageId, block.partIndex, block.timeEnd)
		previewChat: block.chat
		onImageActivated: picture => block.chat.imageClicked(picture)
		onPreviewImagesChanged: entries => {
			if (block.chat && block.chat.model)
				block.chat.model.setPreviewImages(block.index, block.messageId, block.partIndex, entries)
		}
	}
}
