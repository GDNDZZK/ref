import QtQuick
import QtQuick.Controls
import RefGui

// A display LaTeX math block: rendered SVG formula with Source/Formula toggle and Copy action.
Block {
	id: block

	readonly property bool mathAvailable: typeof MathRenderer !== "undefined" && MathRenderer !== null && MathRenderer.available
	property bool showSource: false
	property string mathError: ""
	readonly property bool showFormula: mathAvailable && !block.streaming && !showSource && mathError === ""
	readonly property int mathFontSize: Theme.fontSize + 1
	readonly property string formulaUrl: mathAvailable && !block.streaming
		? MathRenderer.urlFor(block.content, Theme.text.toString(), mathFontSize)
		: ""

	function syncSource() {
		const next = block.content
		const current = sourceText.text
		if (next === current)
			return
		if (current.length > 0 && next.length > current.length && next.startsWith(current)) {
			sourceText.insert(current.length, next.slice(current.length))
			return
		}
		sourceText.text = next
	}

	Component.onCompleted: syncSource()
	onContentChanged: {
		mathError = ""
		syncSource()
	}
	onStreamingChanged: {
		if (!streaming)
			showSource = false
	}
	Connections {
		target: Theme
		function onDarkChanged() {
			block.mathError = ""
		}
	}

	Rectangle {
		id: card

		readonly property int padX: 16
		readonly property int padY: 14
		readonly property int horizontalBarReserve: 8
		readonly property real availWidth: Math.max(0, width - 2 * padX)
		readonly property bool overflowsHorizontally: formulaImage.logicalWidth > availWidth
		readonly property real formulaAreaHeight: Math.max(
			48,
			(formulaImage.logicalHeight > 0 ? formulaImage.logicalHeight : 20)
				+ 2 * padY
				+ (overflowsHorizontally ? horizontalBarReserve : 0)
		)
		readonly property real sourceAreaHeight: header.height + sourceText.height + (errorBanner.visible ? errorBanner.height : 0)

		width: block.columnWidth
		height: block.showFormula ? formulaAreaHeight : sourceAreaHeight
		radius: Theme.radius
		color: Theme.codeBackground
		border.color: Theme.border
		clip: true

		HoverHandler {
			id: cardHover
		}

		Item {
			id: formulaContainer
			anchors.fill: parent
			visible: block.showFormula

			Flickable {
				id: scroller

				x: card.padX
				y: 0
				width: card.availWidth
				height: parent.height
				contentWidth: Math.max(width, formulaImage.width)
				contentHeight: parent.height
				clip: true
				boundsBehavior: Flickable.StopAtBounds
				acceptedButtons: Qt.NoButton
				interactive: contentWidth > width

				ScrollBar.horizontal: ThemedScrollBar {
					orientation: Qt.Horizontal
				}

				Image {
					id: formulaImage

					readonly property real dpr: Math.max(1, Screen.devicePixelRatio)
					readonly property real logicalWidth: implicitWidth / dpr
					readonly property real logicalHeight: implicitHeight / dpr

					x: width < scroller.width ? (scroller.width - width) / 2 : 0
					y: (scroller.height - (card.overflowsHorizontally ? card.horizontalBarReserve : 0) - height) / 2
					width: logicalWidth
					height: logicalHeight
					asynchronous: true
					fillMode: Image.PreserveAspectFit
					smooth: false
					source: block.showFormula ? block.formulaUrl : ""
					onStatusChanged: {
						if (status === Image.Error && block.mathAvailable) {
							const err = MathRenderer.errorFor(formulaImage.source.toString())
							block.mathError = err !== "" ? err : qsTr("Failed to render formula")
						}
					}
				}
			}

			Rectangle {
				anchors { top: parent.top; right: parent.right; topMargin: 6; rightMargin: 6 }
				width: formulaActions.implicitWidth + 4
				height: formulaActions.implicitHeight + 4
				radius: Theme.radiusSmall
				color: Qt.alpha(Theme.surface, 0.92)
				border.color: Theme.border
				opacity: cardHover.hovered || formulaActionsHover.hovered ? 1 : 0
				visible: opacity > 0

				Behavior on opacity { NumberAnimation { duration: Motion.quick; easing.type: Motion.ease } }

				HoverHandler {
					id: formulaActionsHover
				}

				Row {
					id: formulaActions
					anchors.centerIn: parent
					spacing: 2

					TextButton {
						id: formulaSourceButton
						text: qsTr("Source")
						onClicked: block.showSource = true
					}

					TextButton {
						id: formulaCopyButton
						text: formulaCopiedFlag.copied ? qsTr("Copied") : qsTr("Copy")
						onClicked: {
							Clipboard.setText(block.content)
							formulaCopiedFlag.flash()
						}

						CopiedFlag { id: formulaCopiedFlag }
					}
				}
			}
		}

		Item {
			id: header
			width: parent.width
			height: 34
			visible: !block.showFormula

			Text {
				textFormat: Text.PlainText
				anchors { left: parent.left; leftMargin: 14; verticalCenter: parent.verticalCenter }
				text: qsTr("LaTeX")
				color: Theme.textMuted
				font.family: Theme.monoFamily
				font.pixelSize: Theme.smallFontSize
			}

			Row {
				anchors { right: parent.right; rightMargin: 8; verticalCenter: parent.verticalCenter }
				spacing: 4

				TextButton {
					id: mathToggleButton
					visible: block.mathAvailable && !block.streaming && block.mathError === ""
					text: qsTr("Formula")
					onClicked: block.showSource = false
				}

				TextButton {
					id: copyButton
					text: copiedFlag.copied ? qsTr("Copied") : qsTr("Copy")
					onClicked: {
						Clipboard.setText(block.content)
						copiedFlag.flash()
					}

					CopiedFlag { id: copiedFlag }
				}
			}
		}

		TextEdit {
			id: sourceText
			y: header.height
			width: parent.width
			visible: !block.showFormula
			leftPadding: 14
			rightPadding: 14
			bottomPadding: 12
			readOnly: true
			selectByMouse: true
			wrapMode: TextEdit.Wrap
			textFormat: TextEdit.PlainText
			color: Theme.text
			selectionColor: Theme.selection
			selectedTextColor: Theme.text
			font.family: Theme.monoFamily
			font.pixelSize: Theme.codeFontSize
		}

		Item {
			id: errorBanner
			y: header.height + sourceText.height
			width: parent.width
			height: visible ? errorText.implicitHeight + 16 : 0
			visible: !block.showFormula && !block.streaming && block.mathError !== ""

			Rectangle {
				width: parent.width
				height: 1
				color: Theme.border
			}

			Text {
				id: errorText
				anchors { left: parent.left; right: parent.right; verticalCenter: parent.verticalCenter; leftMargin: 14; rightMargin: 14 }
				textFormat: Text.PlainText
				wrapMode: Text.Wrap
				color: Theme.dangerText
				font.pixelSize: Theme.smallFontSize
				text: block.mathError === qsTr("Failed to render formula")
					? block.mathError
					: qsTr("Failed to render formula") + ": " + block.mathError
			}
		}
	}
}
