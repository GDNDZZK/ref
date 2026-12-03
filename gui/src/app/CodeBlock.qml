// Adapted from an early version of LightBlueCube/qutie
import QtQuick
import RefGui
import org.kde.syntaxhighlighting

// A fenced code block: language label, copy action and highlighted source.
Block {
	id: block

	required property string language
	readonly property bool isMermaid: block.language.trim().toLowerCase() === "mermaid"
	readonly property bool mermaidAvailable: typeof Mermaid !== "undefined" && Mermaid !== null && Mermaid.available
	property bool showMermaidSource: false
	property string mermaidError: ""
	readonly property bool showMermaidDiagram: isMermaid && mermaidAvailable && !block.streaming && !showMermaidSource && mermaidError === ""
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
	readonly property string diagramUrl: isMermaid && mermaidAvailable && !block.streaming
		? Mermaid.urlFor(block.content, mermaidTheme)
		: ""

	function syncSource() {
		const next = block.content
		const current = source.text
		if (next === current)
			return
		if (current.length > 0 && next.length > current.length && next.startsWith(current)) {
			source.insert(current.length, next.slice(current.length))
			return
		}
		source.text = next
	}

	Component.onCompleted: syncSource()
	onContentChanged: {
		mermaidError = ""
		syncSource()
	}
	onStreamingChanged: {
		if (!streaming)
			showMermaidSource = false
	}
	Connections {
		target: Theme
		function onDarkChanged() {
			block.mermaidError = ""
		}
	}
	Rectangle {
		readonly property real bodyHeight: block.showMermaidDiagram
			? diagramContainer.height
			: (source.height + (errorBanner.visible ? errorBanner.height : 0))
		width: block.columnWidth
		height: header.height + bodyHeight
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
				text: block.language || qsTr("text")
				color: Theme.textMuted
				font.family: Theme.monoFamily
				font.pixelSize: Theme.smallFontSize
			}

			Row {
				anchors { right: parent.right; rightMargin: 8; verticalCenter: parent.verticalCenter }
				spacing: 4

				TextButton {
					id: mermaidToggleButton
					visible: block.isMermaid && block.mermaidAvailable && !block.streaming && block.mermaidError === ""
					text: block.showMermaidSource ? qsTr("Diagram") : qsTr("Source")
					onClicked: block.showMermaidSource = !block.showMermaidSource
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

		Item {
			id: diagramContainer
			y: header.height
			width: parent.width
			height: visible ? Math.max(diagramImage.logicalWidth > 0 ? diagramImage.height + 24 : 64, 0) : 0
			visible: block.showMermaidDiagram
			readonly property bool ready: diagramImage.status === Image.Ready
			readonly property real hoverDim: 0.12
			readonly property int cornerIcon: 20

			Rectangle {
				width: parent.width
				height: 1
				color: Theme.border
			}

			Image {
				id: diagramImage
				anchors.centerIn: parent
				readonly property real dpr: Math.max(1, Screen.devicePixelRatio)
				readonly property real logicalWidth: implicitWidth / dpr
				readonly property real logicalHeight: implicitHeight / dpr
				readonly property real maxDiagramWidth: Math.max(0, block.columnWidth - 28)
				width: logicalWidth > 0 ? Math.min(logicalWidth, maxDiagramWidth) : 0
				height: logicalWidth > 0 ? width * (logicalHeight / logicalWidth) : 0
				asynchronous: true
				fillMode: Image.PreserveAspectFit
				smooth: width !== logicalWidth
				source: block.showMermaidDiagram ? block.diagramUrl : ""
				onStatusChanged: {
					if (status === Image.Error && block.mermaidAvailable) {
						const err = Mermaid.errorFor(source.toString())
						block.mermaidError = err !== "" ? err : qsTr("Failed to render diagram")
					}
				}
			}

			Rectangle {
				anchors.fill: parent
				anchors.topMargin: 1
				bottomLeftRadius: Theme.radius
				bottomRightRadius: Theme.radius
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
				enabled: diagramContainer.ready && block.chat !== null
				onTapped: {
					if (block.chat) {
						block.chat.imageClicked({
							sourceUrl: block.diagramUrl,
							name: block.language || "mermaid",
							mime: "image/svg+xml",
							size: 0
						})
					}
				}
			}
			Accessible.role: Accessible.Button
			Accessible.name: block.language || "mermaid"
		}

		TextEdit {
			id: source
			y: header.height
			width: parent.width
			visible: !block.showMermaidDiagram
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
			y: header.height + source.height
			width: parent.width
			height: visible ? errorText.implicitHeight + 16 : 0
			visible: !block.showMermaidDiagram && block.mermaidError !== ""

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
				text: block.mermaidError === qsTr("Failed to render diagram")
					? block.mermaidError
					: qsTr("Failed to render diagram") + ": " + block.mermaidError
			}
		}

		// An empty or unknown language resolves to no definition: plain text.
		SyntaxHighlighter {
			textEdit: source
			definition: block.language
			theme: Theme.syntaxTheme
		}
	}
}
