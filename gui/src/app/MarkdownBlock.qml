// Adapted from an early version of LightBlueCube/qutie
import QtQuick
import RefGui

// Assistant prose, rendered as Markdown while it streams.
Block {
	id: block

	required property string messageId
	required property int partIndex
	required property real timeEnd
	required property var previewContext

	ProseText {
		id: prose
		width: block.columnWidth
		streaming: block.streaming
		imageContext: block.contextForImages(block.previewContext, block.messageId, block.partIndex, block.timeEnd)
		previewChat: block.chat
		onImageActivated: picture => block.chat.imageClicked(picture)
		onPreviewImagesChanged: entries => {
			if (block.chat && block.chat.model)
				block.chat.model.setPreviewImages(block.index, block.messageId, block.partIndex, entries)
		}
		textFormat: TextEdit.MarkdownText
		markdownSource: block.content

		StreamCaret {
			visible: block.streaming
			anchorRect: prose.positionToRectangle(prose.length)
		}
	}
}
