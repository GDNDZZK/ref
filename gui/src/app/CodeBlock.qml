// Adapted from an early version of LightBlueCube/qutie
import QtQuick
import RefGui

// A fenced code block: delegates presentation to CodeCard inside a conversation Block.
Block {
	id: block

	required property string language
	required property bool fenceClosed
	readonly property alias isMermaid: card.isMermaid
	readonly property alias mermaidAvailable: card.mermaidAvailable
	property alias showMermaidSource: card.showMermaidSource
	property alias mermaidError: card.mermaidError
	readonly property alias showMermaidDiagram: card.showMermaidDiagram
	readonly property alias mermaidTheme: card.mermaidTheme
	readonly property alias diagramUrl: card.diagramUrl

	CodeCard {
		id: card
		width: block.columnWidth
		content: block.content
		language: block.language
		streaming: block.streaming
		fenceClosed: block.fenceClosed
		onImageClicked: image => {
			if (block.chat)
				block.chat.imageClicked(image)
		}
	}
}
