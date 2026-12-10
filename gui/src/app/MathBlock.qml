import QtQuick
import RefGui

// A display LaTeX math block: delegates presentation to MathCard inside a conversation Block.
Block {
	id: block

	readonly property alias mathAvailable: card.mathAvailable
	property alias showSource: card.showSource
	property alias mathError: card.mathError
	readonly property alias showFormula: card.showFormula
	readonly property alias mathFontSize: card.mathFontSize
	readonly property alias formulaUrl: card.formulaUrl

	MathCard {
		id: card
		width: block.columnWidth
		content: block.content
		streaming: block.streaming
	}
}
