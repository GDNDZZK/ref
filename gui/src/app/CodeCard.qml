// Adapted from an early version of LightBlueCube/qutie
import QtQuick
import QtQuick.Controls.Basic
import RefGui
import org.kde.syntaxhighlighting

// A fenced code card: language label, copy action, highlighted source, and Mermaid diagram rendering.
Rectangle {
	id: card

	property string content: ""
	property string language: ""
	property bool streaming: false

	signal imageClicked(var image)

	readonly property bool isMermaid: language.trim().toLowerCase() === "mermaid"
	readonly property bool mermaidAvailable: typeof Mermaid !== "undefined" && Mermaid !== null && Mermaid.available
	readonly property int mermaidTrialInterval: 250
	property string lastValidDiagramUrl: ""
	property bool showMermaidSource: false
	property string mermaidError: ""
	readonly property bool showMermaidDiagram: isMermaid && mermaidAvailable && !showMermaidSource && mermaidError === "" && (!streaming || lastValidDiagramUrl !== "")
	readonly property var mermaidTheme: ({
		bg: Theme.background.toString(),
		fg: Theme.text.toString(),
		line: Theme.text.toString(),
		accent: (Theme.dark ? Theme.accent : Theme.accentText).toString(),
		muted: Theme.textMuted.toString(),
		surface: Theme.surface.toString(),
		surfaceAlt: Theme.surfaceHover.toString(),
		border: Theme.border.toString(),
		error: Theme.danger.toString(),
		fontFamily: Qt.application.font.family,
		fontFamilyMono: Theme.monoFamily
	})
	readonly property real effectiveDpr: Math.max(1, (Screen.devicePixelRatio || 1) * UiScale.factor)
	readonly property string diagramUrl: isMermaid && mermaidAvailable
		? (streaming ? lastValidDiagramUrl : Mermaid.urlFor(content, mermaidTheme, effectiveDpr))
		: ""
	readonly property real bodyHeight: showMermaidDiagram
		? diagramContainer.height
		: (viewport.height + (errorBanner.visible ? errorBanner.height : 0))

	function syncSource() {
		const next = content
		const current = source.text
		if (next === current)
			return
		if (current.length > 0 && next.length > current.length && next.startsWith(current)) {
			source.insert(current.length, next.slice(current.length))
			return
		}
		source.text = next
	}

	function scheduleMermaidTrial() {
		if (streaming && isMermaid && mermaidAvailable && !mermaidTrialTimer.running)
			mermaidTrialTimer.start()
	}

	Timer {
		id: mermaidTrialTimer
		interval: card.mermaidTrialInterval
		repeat: false
		onTriggered: {
			if (card.streaming && card.isMermaid && card.mermaidAvailable)
				Mermaid.requestTrial(card, card.content, card.mermaidTheme, card.effectiveDpr)
		}
	}

	Component.onCompleted: { syncSource(); scheduleMermaidTrial() }
	onContentChanged: {
		mermaidError = ""
		syncSource()
		scheduleMermaidTrial()
	}
	onMermaidThemeChanged: scheduleMermaidTrial()
	onEffectiveDprChanged: scheduleMermaidTrial()
	onStreamingChanged: {
		if (!streaming) {
			mermaidTrialTimer.stop()
			lastValidDiagramUrl = ""
			showMermaidSource = false
		}
	}
	Connections {
		target: Theme
		function onDarkChanged() {
			card.mermaidError = ""
			card.scheduleMermaidTrial()
		}
	}
	Connections {
		target: card.mermaidAvailable ? Mermaid : null
		function onTrialFinished(owner, url, ok) {
			if (owner === card && ok && card.streaming && card.isMermaid)
				card.lastValidDiagramUrl = url
		}
	}

	implicitHeight: header.height + bodyHeight
	height: implicitHeight
	radius: Theme.radius
	color: Theme.codeBackground
	border.color: Theme.border

	Item {
		id: header
		width: parent.width
		height: 34

		Text {
			textFormat: Text.PlainText
			anchors { left: parent.left; leftMargin: 14; verticalCenter: parent.verticalCenter }
			text: card.language || qsTr("text")
			color: Theme.textMuted
			font.family: Theme.monoFamily
			font.pixelSize: Theme.smallFontSize
		}

		Row {
			anchors { right: parent.right; rightMargin: 8; verticalCenter: parent.verticalCenter }
			spacing: 4

			TextButton {
				id: mermaidToggleButton
				visible: card.isMermaid && card.mermaidAvailable && card.mermaidError === "" && (!card.streaming || card.lastValidDiagramUrl !== "")
				text: card.showMermaidSource ? qsTr("Diagram") : qsTr("Source")
				onClicked: card.showMermaidSource = !card.showMermaidSource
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

	Item {
		id: diagramContainer
		y: header.height
		width: parent.width
		height: visible ? Math.max(diagramImage.logicalWidth > 0 ? diagramImage.height + 24 : 64, 0) : 0
		visible: card.showMermaidDiagram
		readonly property bool ready: diagramImage.status === Image.Ready
		readonly property real hoverDim: 0.12
		readonly property int cornerIcon: 20

		Rectangle {
			width: parent.width
			height: 1
			color: Theme.border
		}

		Rectangle {
			anchors { fill: parent; topMargin: 1; leftMargin: 1; rightMargin: 1; bottomMargin: 1 }
			bottomLeftRadius: Math.max(0, Theme.radius - 1)
			bottomRightRadius: Math.max(0, Theme.radius - 1)
			color: Theme.background
		}

		Image {
			id: diagramImage
			anchors.centerIn: parent
			readonly property real dpr: card.effectiveDpr
			readonly property real logicalWidth: implicitWidth / dpr
			readonly property real logicalHeight: implicitHeight / dpr
			readonly property real maxDiagramWidth: Math.max(0, card.width - 28)
			width: logicalWidth > 0 ? Math.min(logicalWidth, maxDiagramWidth) : 0
			height: logicalWidth > 0 ? width * (logicalHeight / logicalWidth) : 0
			asynchronous: true
			retainWhileLoading: true
			fillMode: Image.PreserveAspectFit
			smooth: width !== logicalWidth || Math.abs((Screen.devicePixelRatio || 1) * UiScale.factor - dpr) > 0.001
			source: card.showMermaidDiagram ? card.diagramUrl : ""
			onStatusChanged: {
				if (status === Image.Error && card.mermaidAvailable && !card.streaming) {
					const err = Mermaid.errorFor(source.toString())
					card.mermaidError = err !== "" ? err : qsTr("Failed to render diagram")
				}
			}
		}

		Rectangle {
			anchors { fill: parent; topMargin: 1; leftMargin: 1; rightMargin: 1; bottomMargin: 1 }
			bottomLeftRadius: Math.max(0, Theme.radius - 1)
			bottomRightRadius: Math.max(0, Theme.radius - 1)
			color: Qt.rgba(0, 0, 0, diagramHover.hovered && diagramContainer.ready ? diagramContainer.hoverDim : 0)

			Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }

			Rectangle {
				anchors { right: parent.right; bottom: parent.bottom; margins: 8 }
				width: diagramContainer.cornerIcon + 8
				height: diagramContainer.cornerIcon + 8
				radius: Theme.radiusSmall
				color: Qt.rgba(0, 0, 0, 0.52)
				opacity: diagramHover.hovered && diagramContainer.ready ? 1 : 0

				Behavior on opacity { NumberAnimation { duration: Motion.quick; easing.type: Motion.ease } }

				Icon {
					anchors.centerIn: parent
					size: diagramContainer.cornerIcon
					name: "maximize"
					color: "white"
				}
			}
		}

		HoverHandler {
			id: diagramHover
			cursorShape: diagramContainer.ready ? Qt.PointingHandCursor : Qt.ArrowCursor
		}
		TapHandler {
			enabled: diagramContainer.ready
			onTapped: {
				card.imageClicked({
					sourceUrl: card.diagramUrl,
					name: card.language || "mermaid",
					mime: "image/svg+xml",
					size: 0
				})
			}
		}
		Accessible.role: Accessible.Button
		Accessible.name: card.language || "mermaid"
	}

	Flickable {
		id: viewport
		objectName: "codeCardViewport"
		y: header.height
		width: card.width
		height: source.implicitHeight
		visible: !card.showMermaidDiagram
		contentWidth: source.width
		contentHeight: height
		flickableDirection: Flickable.HorizontalFlick
		boundsBehavior: Flickable.StopAtBounds
		clip: true
		acceptedButtons: Qt.NoButton
		interactive: contentWidth > width

		ScrollBar.horizontal: ScrollBar {
			id: sideBar
			policy: ScrollBar.AlwaysOn
			visible: size < 1
			contentItem: ScrollHandle {
				implicitHeight: thickness
				pressed: sideBar.pressed
			}
		}

		TextEdit {
			id: source
			objectName: "codeCardSource"
			width: Math.max(viewport.width, Math.ceil(source.contentWidth) + source.leftPadding + source.rightPadding)
			leftPadding: 14
			rightPadding: 14
			bottomPadding: 12
			readOnly: true
			selectByMouse: true
			wrapMode: TextEdit.NoWrap
			textFormat: TextEdit.PlainText
			color: Theme.text
			selectionColor: Theme.selection
			selectedTextColor: Theme.text
			font.family: Theme.monoFamily
			font.pixelSize: Theme.codeFontSize
		}
	}

	Item {
		id: errorBanner
		y: header.height + viewport.height
		width: parent.width
		height: visible ? errorText.implicitHeight + 16 : 0
		visible: !card.showMermaidDiagram && card.mermaidError !== ""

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
			text: card.mermaidError === qsTr("Failed to render diagram")
				? card.mermaidError
				: qsTr("Failed to render diagram") + ": " + card.mermaidError
		}
	}

	// An empty or unknown language resolves to no definition: plain text.
	SyntaxHighlighter {
		textEdit: source
		definition: card.language
		theme: Theme.syntaxTheme
	}
}
