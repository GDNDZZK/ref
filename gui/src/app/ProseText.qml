// Adapted from an early version of LightBlueCube/qutie
pragma ComponentBehavior: Bound
import QtQuick
import RefGui

// Read-only, selectable text in the conversation's body style.
TextEdit {
	id: prose

	property bool streaming: false
	property bool highlightImageTokens: false
	property string markdownSource: ""
	property var imageContext: ({})
	property var previewChat: null
	property bool trackingImageLayout: false
	property real trackedY: -1
	signal imageActivated(var picture)
	signal previewImagesChanged(var entries)
	readonly property real effectiveDpr: Math.max(1, (Screen.devicePixelRatio || 1) * UiScale.factor)

	readOnly: true
	textFormat: TextEdit.PlainText // Markdown items say so; text from outside is never read as markup
	selectByMouse: true
	wrapMode: TextEdit.Wrap
	color: Theme.text
	selectionColor: Theme.selection
	selectedTextColor: Theme.text
	font.pixelSize: Theme.fontSize

	function copySelection() {
		if (selectedText.length === 0)
			return
		if (textFormat === TextEdit.PlainText) {
			copy()
			return
		}
		Clipboard.setText(markdown.copyText(selectionStart, selectionEnd).replace(/[\u2028\u2029]/g, "\n"))
	}

	Keys.onPressed: event => {
		if (event.matches(StandardKey.Copy) && selectedText.length > 0) {
			copySelection()
			event.accepted = true
		}
	}

	onLinkActivated: link => {
		if (!markdown.activateInlineImage(link))
			Links.open(link)
	}
	onWidthChanged: markdown.resizeImages(width)

	Connections {
		target: prose.previewChat && prose.imageContext.sessionId ? prose.previewChat.session : null
		function onPreviewRetrying(imageId) { markdown.previewRetrying(imageId) }
	}

	// Only pending images need viewport checks. Include the document line and every clipping ancestor.
	Timer {
		interval: 80
		repeat: true
		running: markdown.previewsPending && prose.visible && !!prose.Window.window && prose.Window.window.visible
		onRunningChanged: {
			if (!running && markdown.previewsPending)
				markdown.updateImageVisibility(null)
		}
		onTriggered: markdown.updateImageVisibility(prose)
	}

	Repeater {
		model: markdown.imageActions
		delegate: Rectangle {
			id: action
			objectName: "previewAction"
			required property var modelData
			readonly property rect caret: prose.positionToRectangle(modelData.position)
			x: caret.x
			y: caret.y
			width: Math.max(1, Math.min(prose.width - x, prose.positionToRectangle(modelData.position + 1).x - x))
			height: caret.height
			color: "transparent"
			border.color: Theme.accentText
			border.width: activeFocus ? 1 : 0
			activeFocusOnTab: true
			Accessible.role: Accessible.Button
			Accessible.name: modelData.label
			Accessible.onPressAction: markdown.activateInlineImage(modelData.link)
			Keys.onReturnPressed: markdown.activateInlineImage(modelData.link)
			Keys.onSpacePressed: markdown.activateInlineImage(modelData.link)
		}
	}

	MarkdownDocument {
		id: markdown
		imageContext: prose.imageContext
		onImageLayoutChanging: {
			const chat = prose.previewChat
			prose.trackingImageLayout = !!chat && chat.capturePreviewAnchor()
			if (!prose.trackingImageLayout)
				return
			const y = prose.mapFromItem(chat, 0, 0).y
			prose.trackedY = -1
			if (y > 0 && y < prose.height) {
				const pos = prose.positionAt(0, y)
				markdown.trackPosition(pos)
				prose.trackedY = prose.positionToRectangle(pos).y
			}
		}
		onImageLayoutChanged: {
			if (!prose.trackingImageLayout || !prose.previewChat)
				return
			prose.trackingImageLayout = false
			const chat = prose.previewChat
			if (prose.trackedY >= 0)
				chat.anchorOffset += prose.positionToRectangle(markdown.trackedPosition()).y - prose.trackedY
			chat.restoreAnchor()
		}
		onImageActivated: picture => prose.imageActivated(picture)
		onPreviewImagesChanged: entries => prose.previewImagesChanged(entries)
		onOpenLink: address => Links.open(address)
		onCopyAddress: address => Clipboard.setText(address)
		document: prose.textDocument
		enabled: prose.textFormat !== TextEdit.PlainText
		source: prose.markdownSource
		streaming: prose.streaming
		linkColor: Theme.accentText
		codeBackground: Theme.codeBackground
		markBackground: Theme.matchBackground
		quoteColor: Theme.textMuted
		monoFamily: Theme.monoFamily
		textColor: prose.color
		fontSize: prose.font.pixelSize
		devicePixelRatio: prose.effectiveDpr
		mathService: typeof MathRenderer !== "undefined" ? MathRenderer : null
	}

	LinkColorizer {
		document: prose.highlightImageTokens ? prose.textDocument : null
		color: Theme.accentText
		streaming: prose.streaming
		highlightImageTokens: prose.highlightImageTokens
	}

	HoverHandler {
		id: linkHover
		cursorShape: prose.hoveredLink ? Qt.PointingHandCursor : Qt.IBeamCursor
	}

	// Shows where a link leads before it is clicked, so its label cannot hide the target. Most texts
	// (every table cell among them) are never hovered over a link, so the tip is made when the first
	// link is hovered and kept after that.
	property bool linkTipWanted: false
	onHoveredLinkChanged: {
		if (hoveredLink !== "")
			linkTipWanted = true
	}

	Loader {
		id: linkTipLoader
		objectName: "linkPreviewTipLoader"
		active: prose.linkTipWanted

		sourceComponent: PlainToolTip {
			id: linkTip
			objectName: "linkPreviewTip"

			readonly property int gapAbove: 10
			readonly property int gapBelow: 20
			// The tip's size in this text's coordinates: the window's zoom scales them, not the popup.
			readonly property real tipWidth: implicitWidth / uiScale
			readonly property real tipHeight: implicitHeight / uiScale
			readonly property point pointer: linkHover.point.position
			readonly property bool fitsAbove: pointer.y >= tipHeight + gapAbove

			parent: prose // a popup in a Loader is not a visual child of anything
			visible: prose.hoveredLink !== ""
			delay: 0
			text: {
				const link = prose.hoveredLink.trim()
				const tip = markdown.inlineImageTip(link)
				if (tip !== "")
					return tip
				return Links.isAllowed(link) ? link : qsTr("Blocked link: %1").arg(link)
			}
			x: Math.max(0, Math.min(Math.max(0, prose.width - tipWidth), pointer.x - tipWidth / 2))
			y: fitsAbove ? pointer.y - tipHeight - gapAbove : pointer.y + gapBelow
		}
	}
}
