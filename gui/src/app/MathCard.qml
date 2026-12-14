import QtQuick
import QtQuick.Controls
import RefGui

// A display LaTeX math card: rendered SVG formula with Source/Formula toggle and Copy action.
Rectangle {
	id: card

	property string content: ""
	property bool streaming: false

	readonly property bool mathAvailable: typeof MathRenderer !== "undefined" && MathRenderer !== null && MathRenderer.available
	readonly property int trialInterval: 180
	property string lastValidUrl: ""
	property bool showSource: false
	property string mathError: ""
	readonly property bool showFormula: mathAvailable && !showSource && mathError === "" && (!streaming || lastValidUrl !== "")
	readonly property int mathFontSize: Theme.fontSize + 1
	readonly property real effectiveDpr: Math.max(1, (Screen.devicePixelRatio || 1) * UiScale.factor)
	readonly property string formulaUrl: streaming
		? lastValidUrl
		: (mathAvailable ? MathRenderer.urlFor(content, Theme.text.toString(), mathFontSize, true, effectiveDpr) : "")

	readonly property int padX: 16
	readonly property int padY: 6
	readonly property int horizontalBarReserve: 8
	readonly property real availWidth: Math.max(0, width - 2 * padX)
	readonly property bool overflowsHorizontally: formulaImage.logicalWidth > availWidth
	readonly property real formulaAreaHeight: Math.max(
		36,
		(formulaImage.logicalHeight > 0 ? formulaImage.logicalHeight : 20)
			+ 2 * padY
			+ (overflowsHorizontally ? horizontalBarReserve : 0)
	)
	readonly property real sourceAreaHeight: header.height + sourceText.height + (errorBanner.visible ? errorBanner.height : 0)

	function syncSource() {
		const next = content
		const current = sourceText.text
		if (next === current)
			return
		if (current.length > 0 && next.length > current.length && next.startsWith(current)) {
			sourceText.insert(current.length, next.slice(current.length))
			return
		}
		sourceText.text = next
	}

	function scheduleTrial() {
		if (streaming && mathAvailable && !trialTimer.running)
			trialTimer.start()
	}

	Timer {
		id: trialTimer
		interval: card.trialInterval
		repeat: false
		onTriggered: {
			if (card.streaming && card.mathAvailable)
				MathRenderer.requestTrial(card, card.content, Theme.text.toString(), card.mathFontSize, card.effectiveDpr)
		}
	}

	Component.onCompleted: { syncSource(); scheduleTrial() }
	onContentChanged: {
		mathError = ""
		syncSource()
		scheduleTrial()
	}
	onEffectiveDprChanged: scheduleTrial()
	onMathFontSizeChanged: scheduleTrial()
	onStreamingChanged: {
		if (!streaming) {
			trialTimer.stop()
			lastValidUrl = ""
			showSource = false
		}
	}
	Connections {
		target: Theme
		function onDarkChanged() {
			card.mathError = ""
			card.scheduleTrial()
		}
	}
	Connections {
		target: card.mathAvailable ? MathRenderer : null
		function onTrialFinished(owner, url, ok) {
			if (owner === card && ok && card.streaming)
				card.lastValidUrl = url
		}
	}

	implicitHeight: showFormula ? formulaAreaHeight : sourceAreaHeight
	height: implicitHeight
	radius: Theme.radius
	color: showFormula ? "transparent" : Theme.codeBackground
	border.color: showFormula ? "transparent" : Theme.border
	border.width: showFormula ? 0 : 1
	clip: true

	HoverHandler {
		id: cardHover
	}

	Item {
		id: formulaContainer
		anchors.fill: parent
		visible: card.showFormula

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

				readonly property real dpr: card.effectiveDpr
				readonly property real logicalWidth: implicitWidth / dpr
				readonly property real logicalHeight: implicitHeight / dpr

				x: width < scroller.width ? (scroller.width - width) / 2 : 0
				y: (scroller.height - (card.overflowsHorizontally ? card.horizontalBarReserve : 0) - height) / 2
				width: logicalWidth
				height: logicalHeight
				asynchronous: true
				retainWhileLoading: true
				fillMode: Image.PreserveAspectFit
				smooth: Math.abs((Screen.devicePixelRatio || 1) * UiScale.factor - dpr) > 0.001
				source: card.showFormula ? card.formulaUrl : ""
				onStatusChanged: {
					if (status === Image.Error && card.mathAvailable && !card.streaming) {
						const err = MathRenderer.errorFor(formulaImage.source.toString())
						card.mathError = err !== "" ? err : qsTr("Failed to render formula")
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
					onClicked: card.showSource = true
				}

				TextButton {
					id: formulaCopyButton
					text: formulaCopiedFlag.copied ? qsTr("Copied") : qsTr("Copy")
					onClicked: {
						Clipboard.setText(card.content)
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
		visible: !card.showFormula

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
				visible: card.mathAvailable && card.mathError === "" && (!card.streaming || card.lastValidUrl !== "")
				text: qsTr("Formula")
				onClicked: card.showSource = false
			}

			TextButton {
				id: copyButton
				text: copiedFlag.copied ? qsTr("Copied") : qsTr("Copy")
				onClicked: {
					Clipboard.setText(card.content)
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
		visible: !card.showFormula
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
		visible: !card.showFormula && !card.streaming && card.mathError !== ""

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
			text: card.mathError === qsTr("Failed to render formula")
				? card.mathError
				: qsTr("Failed to render formula") + ": " + card.mathError
		}
	}
}
