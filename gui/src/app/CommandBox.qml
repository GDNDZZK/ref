import QtQuick
import RefGui
import org.kde.syntaxhighlighting

// A shell command as typed: "$ command" in bold monospace on the code background.
Rectangle {
	id: box

	required property string command
	property bool copyable: false

	readonly property int verticalPadding: 8
	readonly property int horizontalPadding: 10
	readonly property int copyReserve: 28 // keeps the text clear of the copy button

	implicitHeight: commandEdit.height + 2 * verticalPadding
	height: implicitHeight
	radius: Theme.radiusSmall
	color: Theme.codeBackground

	Text {
		id: prompt
		textFormat: Text.PlainText
		x: box.horizontalPadding
		y: box.verticalPadding
		text: "$ "
		color: Theme.textMuted
		font.family: Theme.monoFamily
		font.pixelSize: Theme.codeFontSize
		font.bold: true
	}

	TextEdit {
		id: commandEdit
		objectName: "commandText"
		x: prompt.x + prompt.width
		y: box.verticalPadding
		width: Math.max(0, box.width - commandEdit.x - (box.copyable ? box.copyReserve : box.horizontalPadding))
		textFormat: TextEdit.PlainText
		readOnly: true
		selectByMouse: true
		wrapMode: TextEdit.Wrap
		leftPadding: 0
		rightPadding: 0
		topPadding: 0
		bottomPadding: 0
		text: box.command
		color: Theme.text
		selectionColor: Theme.selection
		selectedTextColor: Theme.text
		font.family: Theme.monoFamily
		font.pixelSize: Theme.codeFontSize
		font.bold: true
	}

	SyntaxHighlighter {
		textEdit: commandEdit
		definition: "Bash"
		theme: Theme.syntaxTheme
	}

	HoverCopyButton {
		anchors { top: parent.top; right: parent.right; margins: 4 }
		visible: box.copyable
		text: box.command
	}
}
