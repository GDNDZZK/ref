pragma ComponentBehavior: Bound

import QtQuick
import QtQuick.Controls.Basic
import RefGui

// Rows of monospace text with an optional line number gutter and sign column, each row
// on its own background: diffs, file contents and search results. Lines are not wrapped;
// a wider block scrolls sideways. Over `previewLines` rows are cut until asked for.
//
// A row is {text, kind} with optional `number` and `sign`; the kinds and what they look like
// are in `styles`.
Item {
	id: view

	required property var rows
	property bool showAll: false
	property string copyText: ""
	property bool expandable: true
	property string filePath: ""
	property int highlightMode: LineViewDocument.Plain

	signal showAllRequested()

	property int previewLines: 200
	property string moreText: qsTr("Show %n more line(s)", "", hiddenRows)
	readonly property int rowHeight: 18
	readonly property int gutterGap: 12
	readonly property int signWidth: 16
	readonly property int sidePadding: 8
	readonly property real gutterOpacity: 0.7
	readonly property int scrollBarRoom: 8 // under the last row, while the block scrolls sideways
	readonly property var styles: ({
		"line": { background: "transparent", color: Theme.text },
		"match": { background: Theme.matchBackground, color: Theme.text },
		"context": { background: "transparent", color: Theme.textMuted },
		"gap": { background: "transparent", color: Theme.textMuted },
		"added": { background: Theme.diffAddedBackground, color: Theme.diffAdded },
		"removed": { background: Theme.diffRemovedBackground, color: Theme.diffRemoved },
		"hunk": { background: Theme.surface, color: Theme.infoText },
		"file": { background: "transparent", color: Theme.textMuted, bold: true }
	})

	readonly property int hiddenRows: showAll ? 0 : Math.max(0, rows.length - previewLines)
	readonly property var shownRows: hiddenRows > 0 ? rows.slice(0, previewLines) : rows
	readonly property int numberChars: shownRows.reduce((most, row) => Math.max(most, row.number ? row.number.length : 0), 0)
	readonly property int textChars: shownRows.reduce((most, row) => Math.max(most, row.text.length), 0)
	readonly property bool hasSigns: shownRows.some(row => row.sign)
	readonly property real gutterWidth: numberChars > 0 ? numberChars * metrics.charWidth + gutterGap : 0
	readonly property real codeWidth: codeText.contentWidth > 0 ? Math.ceil(codeText.contentWidth) : (hasSigns ? signWidth : 0) + textChars * metrics.charWidth
	readonly property real fullWidth: sidePadding + gutterWidth + codeWidth + sidePadding
	// qtextdocumentlayout.cpp:3426 places FixedHeight baseline at 0.8 * H - max(leading, 0).
	readonly property real fixedHeightBaselineFactor: 0.8
	readonly property real baselineShift: Math.round(
		(rowHeight - (metrics.ascent + metrics.descent)) / 2
		+ metrics.ascent
		- (fixedHeightBaselineFactor * rowHeight - Math.max(metrics.leading, 0))
	)

	width: parent.width
	height: scroller.height + (hiddenRows > 0 ? (expandable ? more.height : cappedNote.height) : 0)

	FontMetrics {
		id: metrics
		font.family: Theme.monoFamily
		font.pixelSize: Theme.smallFontSize
		// Touch font.family and font.pixelSize so QML tracks font changes; advanceWidth() alone creates no binding dependency.
		readonly property real charWidth: (font.family.length >= 0 && font.pixelSize > 0) ? advanceWidth("0") : 0
	}

	Flickable {
		id: scroller
		width: parent.width
		height: view.shownRows.length * view.rowHeight + (scroller.contentWidth > scroller.width ? view.scrollBarRoom : 0)
		contentWidth: Math.max(width, view.fullWidth)
		contentHeight: height
		flickableDirection: Flickable.HorizontalFlick
		boundsBehavior: Flickable.StopAtBounds
		clip: true

		ScrollBar.horizontal: ScrollBar {
			id: sideBar
			policy: ScrollBar.AlwaysOn
			visible: size < 1
			contentItem: ScrollHandle {
				implicitHeight: thickness
				pressed: sideBar.pressed
			}
		}

		Column {
			width: scroller.contentWidth

			Repeater {
				model: view.shownRows

				delegate: Rectangle {
					id: row

					required property var modelData
					readonly property var style: view.styles[modelData.kind]

					width: scroller.contentWidth
					height: view.rowHeight
					color: style.background

					Text {
						textFormat: Text.PlainText
						visible: view.gutterWidth > 0
						x: view.sidePadding
						width: view.gutterWidth - view.gutterGap
						anchors.verticalCenter: parent.verticalCenter
						horizontalAlignment: Text.AlignRight
						text: row.modelData.number ?? ""
						color: Theme.textMuted
						opacity: view.gutterOpacity
						font.family: Theme.monoFamily
						font.pixelSize: Theme.microFontSize
					}
					Text {
						textFormat: Text.PlainText
						visible: view.hasSigns
						x: view.sidePadding + view.gutterWidth
						anchors.verticalCenter: parent.verticalCenter
						text: row.modelData.sign ?? ""
						color: row.style.color
						font.family: Theme.monoFamily
						font.pixelSize: Theme.smallFontSize
					}
				}
			}
		}

		TextEdit {
			id: codeText
			objectName: "lineViewCode"
			x: view.sidePadding + view.gutterWidth
			y: view.baselineShift
			width: Math.max(0, scroller.width - x, Math.ceil(codeText.contentWidth))
			height: view.shownRows.length * view.rowHeight
			textFormat: TextEdit.PlainText
			wrapMode: TextEdit.NoWrap
			tabStopDistance: Math.max(1, metrics.charWidth * 4)
			readOnly: true
			selectByMouse: true
			leftPadding: 0
			rightPadding: 0
			topPadding: 0
			bottomPadding: 0
			color: Theme.text
			selectionColor: Theme.selection
			selectedTextColor: Theme.text
			font.family: Theme.monoFamily
			font.pixelSize: Theme.smallFontSize
		}

		LineViewDocument {
			document: codeText.textDocument
			rows: view.shownRows
			filePath: view.filePath
			mode: view.highlightMode
			dark: Theme.dark
			styles: view.styles
			rowHeight: view.rowHeight
			signIndent: view.hasSigns ? view.signWidth : 0
		}
	}

	TextButton {
		id: more
		y: scroller.height
		visible: view.hiddenRows > 0 && view.expandable
		text: view.moreText
		onClicked: view.showAllRequested()
	}

	Text {
		id: cappedNote
		textFormat: Text.PlainText
		y: scroller.height
		x: view.sidePadding
		topPadding: 4
		visible: view.hiddenRows > 0 && !view.expandable
		text: qsTr("+%1 more lines").arg(view.hiddenRows)
		color: Theme.textMuted
		font.family: Theme.monoFamily
		font.pixelSize: Theme.smallFontSize
	}

	HoverCopyButton {
		anchors { top: parent.top; right: parent.right; margins: 4 }
		visible: view.copyText !== ""
		text: view.copyText
	}
}
