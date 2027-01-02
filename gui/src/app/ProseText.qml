// Adapted from an early version of LightBlueCube/qutie
pragma ComponentBehavior: Bound
import QtQuick
import QtQuick.Controls.Basic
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

	// positionToRectangle() is a method, not a notifying binding. Even an
	// unchanged position can move when a preceding paragraph reflows.
	property int taskRevision: 0
	property int codeRevision: 0
	property int imageRevision: 0
	readonly property var codeModel: markdown.codeBlocks
	property var partialRange: null
	onSelectionStartChanged: partialRange = null
	onSelectionEndChanged: partialRange = null

	function endpoint(x, y) {
		for (let i = 0; i < codeViews.count; ++i) {
			const view = codeViews.itemAt(i)
			if (!view || y < view.y || y >= view.y + view.height || x < view.x || x >= view.x + view.width)
				continue
			const p = view.editor.mapFromItem(prose, x, y)
			if (p.y >= view.editor.height)
				return null // the horizontal scroll bar
			return { pos: view.entry.position, id: view.entry.id, index: i, offset: view.editor.positionAt(p.x, p.y), length: view.editor.length }
		}
		return { pos: positionAt(x, y), id: 0 }
	}

	function currentEndpoint(p) {
		return p && p.pos >= 0 && p.pos <= length && (!p.id || (codeModel[p.index]?.id === p.id && codeModel[p.index].position === p.pos))
	}

	// A code anchor occupies one position in the outer document. Keep the
	// two inner offsets as well, including when dragging backwards.
	function selectAcross(a, b, finished) {
		if (!currentEndpoint(a) || !currentEndpoint(b))
			return
		if (a.id === b.id) {
			if (a.id && partialRange)
				deselect()
			return
		}
		const reverse = a.pos > b.pos
		const first = reverse ? b : a
		const last = reverse ? a : b
		const start = first.pos
		const end = last.pos + (last.id ? 1 : 0)
		if (finished)
			forceActiveFocus()
		select(reverse ? end : start, reverse ? start : end)
		partialRange = { first: first, last: last }
	}

	function copySelection() {
		if (selectedText.length === 0)
			return
		if (textFormat === TextEdit.PlainText) {
			copy()
			return
		}
		let value = markdown.copyText(selectionStart, selectionEnd)
		if (partialRange && currentEndpoint(partialRange.first) && currentEndpoint(partialRange.last)) {
			const first = partialRange.first
			const last = partialRange.last
			value = value.slice(first.id ? first.offset : 0, value.length - (last.id ? last.length - last.offset : 0))
		}
		Clipboard.setText(value.replace(/[\u2028\u2029]/g, "\n"))
	}

	Keys.onPressed: event => {
		if (event.matches(StandardKey.SelectAll))
			partialRange = null
		if (event.matches(StandardKey.Copy) && selectedText.length > 0) {
			copySelection()
			event.accepted = true
		}
	}

	onLinkActivated: link => {
		if (!markdown.activateInlineImage(link))
			Links.open(link)
	}
	TapHandler {
		acceptedButtons: Qt.RightButton
		enabled: prose.textFormat !== TextEdit.PlainText && markdown.imageActions.length > 0 && typeof ImageExport !== "undefined" && ImageExport !== null
		onTapped: eventPoint => {
			const link = prose.linkAt(eventPoint.position.x, eventPoint.position.y)
			if (!link)
				return
			const picture = markdown.inlineImageForExport(link, prose)
			if (!picture || !picture.id)
				return
			const source = Object.assign({}, picture, {
				inlineLink: link,
				inlineDocument: markdown
			})
			if (!imageActionsLoader.item) {
				imageActionsLoader.source = Qt.resolvedUrl("ImageActions.qml")
				imageActionsLoader.active = true
			}
			if (imageActionsLoader.item) {
				imageActionsLoader.item.openAt(prose, eventPoint.position, source, () => {
					const current = markdown.inlineImageForExport(link, prose)
					return Boolean(current
						&& current.sessionId === picture.sessionId
						&& current.id === picture.id
						&& current.token === picture.token
						&& current.revision === picture.revision)
				})
			}
		}
	}
	Loader {
		id: imageActionsLoader
		active: false
		source: ""
	}
	property bool imageResizePending: false
	function flushImageResize() {
		imageResizePending = false
		if (prose.visible && width > 0)
			markdown.resizeImages(width)
	}
	function scheduleImageResize() {
		if (!prose.visible || imageResizePending || markdown.imageActions.length === 0)
			return
		imageResizePending = true
		Qt.callLater(flushImageResize)
	}
	onWidthChanged: scheduleImageResize()
	onVisibleChanged: {
		if (!visible)
			return
		if (markdown.imageActions.length > 0) {
			imageRevision += 1
			scheduleImageResize()
		}
		if (markdown.taskDecorations.length > 0)
			taskRevision += 1
		if (prose.codeModel.length > 0)
			codeRevision += 1
	}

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
		model: prose.visible ? markdown.imageActions : []
		delegate: Rectangle {
			id: action
			objectName: "previewAction"
			required property var modelData
			readonly property rect caret: {
				prose.imageRevision
				return prose.positionToRectangle(Math.min(modelData.position, prose.length))
			}
			x: caret.x
			y: caret.y
			width: Math.max(1, Math.min(prose.width - x, prose.positionToRectangle(Math.min(modelData.position + 1, prose.length)).x - x))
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

	Repeater {
		model: prose.visible ? markdown.taskDecorations : []
		delegate: Rectangle {
			objectName: "taskDecoration"
			required property var modelData
			readonly property rect caret: {
				prose.taskRevision
				return prose.positionToRectangle(Math.min(modelData.position, prose.length))
			}
			readonly property bool progress: modelData.state === "in_progress"
			x: caret.x + modelData.dx + (progress ? 0 : (modelData.width - width) / 2)
			y: caret.y + modelData.dy + (modelData.height - height) / 2
			width: modelData.width * (progress ? 0.5 : 0.75)
			height: progress ? modelData.height : Math.max(1, modelData.height / 5)
			color: progress ? prose.color : Theme.textMuted
			Accessible.role: Accessible.Graphic
			Accessible.name: progress ? qsTr("In progress") : qsTr("Cancelled")
		}
	}

	Repeater {
		id: codeViews
		// Keep existing scroll positions when only the document geometry changes.
		model: prose.visible ? prose.codeModel.length : 0
		delegate: Flickable {
			id: viewport
			objectName: "embeddedCodeViewport"
			required property int index
			readonly property var entry: prose.codeModel[index] ?? { id: 0, position: 0, text: "" }
			property alias editor: source
			readonly property rect caret: {
				prose.codeRevision
				return prose.positionToRectangle(Math.min(entry.position, prose.length))
			}
			x: Math.max(0, Math.min(caret.x, prose.width - prose.font.pixelSize))
			y: caret.y
			width: Math.max(0, prose.width - x - prose.rightPadding)
			height: source.implicitHeight + (interactive ? sideBar.implicitHeight : 0)
			contentWidth: source.width
			contentHeight: height
			flickableDirection: Flickable.HorizontalFlick
			boundsBehavior: Flickable.StopAtBounds
			clip: true
			acceptedButtons: Qt.NoButton
			interactive: contentWidth > width

			property bool measurePending: false
			property int lastMeasuredId: 0
			property real lastMeasuredHeight: -1
			property real lastMeasuredFontSize: -1

			function flushMeasure() {
				measurePending = false
				if (!prose.visible)
					return
				const id = entry.id
				const h = Math.ceil(height)
				const fs = prose.font.pixelSize
				if (id > 0 && h > 0 && (id !== lastMeasuredId || h !== lastMeasuredHeight || fs !== lastMeasuredFontSize)) {
					lastMeasuredId = id
					lastMeasuredHeight = h
					lastMeasuredFontSize = fs
					markdown.setCodeHeight(id, h)
				}
				const clamped = Math.max(0, Math.min(contentX, contentWidth - width))
				if (contentX !== clamped)
					contentX = clamped
			}
			function scheduleMeasure() {
				if (!prose.visible || measurePending)
					return
				measurePending = true
				Qt.callLater(flushMeasure)
			}
			Component.onCompleted: scheduleMeasure()
			onHeightChanged: scheduleMeasure()
			onEntryChanged: scheduleMeasure()
			onWidthChanged: scheduleMeasure()
			onContentWidthChanged: scheduleMeasure()

			ScrollBar.horizontal: ScrollBar {
				id: sideBar
				policy: ScrollBar.AlwaysOn
				visible: viewport.interactive
				contentItem: ScrollHandle {
					implicitHeight: thickness
					pressed: sideBar.pressed
				}
			}

			TextEdit {
				id: source
				objectName: "embeddedCodeSource"
				width: Math.max(viewport.width, Math.ceil(contentWidth))
				text: viewport.entry.text
				readOnly: true
				selectByMouse: true
				activeFocusOnTab: viewport.interactive
				wrapMode: TextEdit.NoWrap
				textFormat: TextEdit.PlainText
				color: prose.color
				selectionColor: prose.selectionColor
				selectedTextColor: prose.selectedTextColor
				font.family: Theme.monoFamily
				font.pixelSize: prose.font.pixelSize

				readonly property bool included: prose.selectionStart <= viewport.entry.position && prose.selectionEnd > viewport.entry.position
				persistentSelection: included
				function syncHighlight() {
					if (!included) {
						if (!activeFocus)
							deselect()
						return
					}
					const range = prose.partialRange
					const id = viewport.entry.id
					select(range && range.first.id === id ? range.first.offset : 0,
					       range && range.last.id === id ? range.last.offset : length)
				}
				onIncludedChanged: syncHighlight()
				onTextChanged: if (included) syncHighlight()
				Connections {
					target: prose
					function onPartialRangeChanged() { source.syncHighlight() }
				}
				Keys.onPressed: event => {
					if (event.matches(StandardKey.Copy) && included) {
						prose.copySelection()
						event.accepted = true
					} else if (event.matches(StandardKey.Copy) && selectionStart !== selectionEnd) {
						Clipboard.setText(viewport.entry.text.slice(selectionStart, selectionEnd))
						event.accepted = true
					} else if (!event.modifiers && viewport.interactive && (event.key === Qt.Key_Left || event.key === Qt.Key_Right)) {
						const delta = (event.key === Qt.Key_Right ? 1 : -1) * viewport.width / 2
						viewport.contentX = Math.max(0, Math.min(viewport.contentX + delta, viewport.contentWidth - viewport.width))
						event.accepted = true
					}
				}
			}
		}
	}

	// Observe mouse drags without stealing links, native single-editor
	// selections or touch scrolling. Apply after the native mouse event.
	Item {
		anchors.fill: parent
		visible: codeViews.count > 0
		PointHandler {
			enabled: codeViews.count > 0
			acceptedDevices: PointerDevice.Mouse | PointerDevice.TouchPad
			acceptedButtons: Qt.LeftButton
			target: null
			property var anchor: null
			onCanceled: anchor = null
			onActiveChanged: {
				if (active) {
					anchor = prose.endpoint(point.position.x, point.position.y)
				} else {
					if (anchor)
						Qt.callLater(prose.selectAcross, anchor, prose.endpoint(point.position.x, point.position.y), true)
					anchor = null
				}
			}
			onPointChanged: {
				if (active && anchor)
					Qt.callLater(prose.selectAcross, anchor, prose.endpoint(point.position.x, point.position.y), false)
			}
		}
	}

	MarkdownDocument {
		id: markdown
		imageContext: prose.imageContext
		onImageActionsChanged: if (prose.visible && markdown.imageActions.length > 0) prose.imageRevision += 1
		onTaskDecorationsChanged: if (prose.visible && markdown.taskDecorations.length > 0) prose.taskRevision += 1
		onCodeBlocksChanged: {
			if (prose.visible && prose.codeModel.length > 0)
				prose.codeRevision += 1
			const range = prose.partialRange
			if (range && (!prose.currentEndpoint(range.first) || !prose.currentEndpoint(range.last)))
				prose.partialRange = null
		}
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
