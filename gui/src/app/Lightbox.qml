pragma ComponentBehavior: Bound
import QtQuick
import RefGui

// Pictures at full size over the pane, on a dark scrim. Supports prev/next navigation,
// mouse-wheel and toolbar zoom, drag-to-pan, and double-click zoom toggle.
Item {
	id: lightbox

	property string sessionId
	property var image: null // {id, mime, size, name}
	property var images: []
	property int currentIndex: -1
	property int retrySerial: 0
	onImageChanged: {
		retrySerial = 0
		imageActions.cancel(lightbox)
	}
	property var previewSession: null
	property bool previewsAllowed: false
	property string viewTicket: ""
	onViewTicketChanged: {
		retrySerial = 0
		imageActions.cancel(lightbox)
	}
	onSessionIdChanged: imageActions.cancel(lightbox)
	readonly property string previewToken: previewsAllowed && previewSession && previewSession.previewsReady
		&& image && image.preview && visible && Window.window && Window.window.visible && Window.window.visibility !== Window.Minimized
		? image.token : ""
	function updateTicket() {
		viewTicket = previewSession ? previewSession.selectPreview(lightbox, previewToken) : ""
	}
	onPreviewTokenChanged: updateTicket()
	Timer {
		interval: 80
		repeat: true
		running: lightbox.previewToken !== ""
		onTriggered: lightbox.updateTicket()
	}
	function refreshPreview(id) {
		if (image && image.preview && image.id === id && picture.status !== Image.Loading)
			retrySerial = -Math.abs(retrySerial) - 1
	}
	property real zoom: 1.0
	property real panX: 0
	property real panY: 0

	readonly property int margin: 48
	readonly property real scrimOpacity: 0.72
	readonly property real closedScale: 0.96
	readonly property int captionHeight: 24
	readonly property int toolbarHeight: 34
	readonly property int toolbarBottomGap: 10
	readonly property int navMargin: 16
	readonly property real fitMarginX: margin
	readonly property real fitTopMargin: margin
	readonly property real fitBottomMargin: margin + toolbarHeight + toolbarBottomGap + captionHeight
	readonly property real fitWidth: Math.max(1, viewport.width - 2 * fitMarginX)
	readonly property real fitHeight: Math.max(1, viewport.height - fitTopMargin - fitBottomMargin)
	readonly property real fitCenterY: fitTopMargin + fitHeight / 2
	readonly property real minZoom: 0.25
	readonly property real maxZoom: 5.0
	readonly property real zoomStep: 1.25
	readonly property real wheelZoomStep: 1.15
	readonly property real doubleClickZoom: 2.0
	readonly property bool shown: image !== null
	readonly property bool hasMultiple: images.length > 1
	readonly property string counterText: hasMultiple && currentIndex >= 0 ? (currentIndex + 1) + " / " + images.length : ""
	readonly property bool isExternalSource: Boolean(image && image.sourceUrl)
	readonly property bool isMermaidSource: Boolean(image && image.sourceUrl && image.sourceUrl.toString().startsWith("image://mermaid/"))
	readonly property bool hasSvgBackdrop: isMermaidSource && Boolean(image && (image.svgBackdrop === "light" || image.svgBackdrop === "dark"))
	readonly property color svgBackdropColor: image && image.svgBackdrop === "light"
		? "#fafaf9"
		: (image && image.svgBackdrop === "dark" ? "#16171a" : "transparent")
	Thumbnail.AttachmentState {
		id: attachment
		sessionId: lightbox.sessionId
		imageId: lightbox.image && !lightbox.image.preview && !lightbox.isExternalSource ? lightbox.image.id || "" : ""
		loading: picture.status === Image.Loading
	}

	readonly property string captionText: {
		if (!image)
			return ""
		const sizeLabel = (image.size ?? 0) > 0 ? ToolInfo.sizeText(image.size) : ""
		const parts = [counterText, image.name ?? "", sizeLabel].filter(part => part !== "")
		return parts.join(" \u00b7 ")
	}

	signal closed()

	function resetView() {
		zoom = 1.0
		panX = 0
		panY = 0
	}

	function clampZoom(value) {
		return Math.max(minZoom, Math.min(maxZoom, value))
	}

	function setZoom(value) {
		const next = clampZoom(value)
		zoom = next
		if (next <= 1.0) {
			panX = 0
			panY = 0
		}
	}

	function zoomBy(factor) {
		setZoom(zoom * factor)
	}

	function open(session, picture, list) {
		imageActions.cancel(lightbox)
		if (session !== sessionId)
			image = null // never request the old image ID from the new session
		sessionId = session
		const items = (list && list.length > 0) ? list : (picture ? [picture] : [])
		let idx = -1
		if (picture) {
			idx = picture.token
				? items.findIndex(item => item.token === picture.token)
				: (picture.sourceUrl
					? items.findIndex(item => item.sourceUrl === picture.sourceUrl)
					: items.findIndex(item => item.id === picture.id))
			if (idx < 0) {
				images = [picture]
				idx = 0
			} else {
				images = items
			}
		} else {
			images = items
			idx = items.length > 0 ? 0 : -1
		}
		currentIndex = idx
		image = idx >= 0 ? images[idx] : picture
		resetView()
		forceActiveFocus()
	}

	function refreshPictures(list) {
		const idx = image.token
			? list.findIndex(item => item.token === image.token)
			: list.findIndex(item => item.id === image.id)
		if (idx < 0 || (image.preview && image.revision !== list[idx].revision)) {
			close()
			return
		}
		images = list
		currentIndex = idx
		if (image.name !== list[idx].name || image.size !== list[idx].size || image.mime !== list[idx].mime)
			image = list[idx]
	}

	function prev() {
		imageActions.cancel(lightbox)
		if (images.length <= 1)
			return
		currentIndex = (currentIndex - 1 + images.length) % images.length
		image = images[currentIndex]
		resetView()
	}

	function next() {
		imageActions.cancel(lightbox)
		if (images.length <= 1)
			return
		currentIndex = (currentIndex + 1) % images.length
		image = images[currentIndex]
		resetView()
	}

	function close() {
		imageActions.cancel(lightbox)
		if (image === null)
			return
		image = null
		images = []
		currentIndex = -1
		resetView()
		closed()
	}

	function pointOverControls(p) {
		if (closeButton.contains(lightbox.mapToItem(closeButton, p)))
			return true
		if (retryButton.visible && retryButton.contains(lightbox.mapToItem(retryButton, p)))
			return true
		if (zoomToolbar.contains(lightbox.mapToItem(zoomToolbar, p)))
			return true
		if (captionPill.visible && captionPill.contains(lightbox.mapToItem(captionPill, p)))
			return true
		if (prevButton.visible && prevButton.contains(lightbox.mapToItem(prevButton, p)))
			return true
		if (nextButton.visible && nextButton.contains(lightbox.mapToItem(nextButton, p)))
			return true
		if (exportStatusPill.visible && exportStatusPill.contains(lightbox.mapToItem(exportStatusPill, p)))
			return true
		return false
	}

	function pointInPaintedImage(stageX, stageY) {
		if (lightbox.isMermaidSource) {
			return mermaidSvg.ready && stage.width > 0 && stage.height > 0
				&& stageX >= 0 && stageX <= stage.width && stageY >= 0 && stageY <= stage.height
		}
		if (picture.status !== Image.Ready)
			return false
		const pw = picture.paintedWidth * lightbox.zoom
		const ph = picture.paintedHeight * lightbox.zoom
		if (pw <= 0 || ph <= 0)
			return false
		const rx = (stage.width - pw) / 2
		const ry = (stage.height - ph) / 2
		return stageX >= rx && stageX <= rx + pw && stageY >= ry && stageY <= ry + ph
	}

	function currentExportSource() {
		if (!lightbox.shown || !lightbox.image || !imageActions.available)
			return null
		const current = lightbox.image
		const name = current.name ? String(current.name) : ""
		if (lightbox.isMermaidSource) {
			if (!mermaidSvg.ready || mermaidSvg.sourceUrl === "")
				return null
			const bg = lightbox.hasSvgBackdrop
				? lightbox.svgBackdropColor.toString()
				: (current.background ? String(current.background) : Theme.background.toString())
			return {
				sourceUrl: mermaidSvg.sourceUrl,
				name: name,
				background: bg
			}
		}
		if (picture.status !== Image.Ready)
			return null
		if (lightbox.isExternalSource) {
			return {
				sourceUrl: String(current.sourceUrl),
				name: name
			}
		}
		if (current.preview === true) {
			if (!lightbox.sessionId || !current.id || !lightbox.viewTicket)
				return null
			return {
				sessionId: lightbox.sessionId,
				id: String(current.id),
				name: name,
				preview: true,
				token: String(current.token ?? ""),
				revision: current.revision,
				viewTicket: lightbox.viewTicket
			}
		}
		if (!lightbox.sessionId || !current.id || attachment.errorCode !== "")
			return null
		return {
			sessionId: lightbox.sessionId,
			id: String(current.id),
			name: name,
			preview: false,
			cacheGeneration: attachment.cacheGeneration,
			sessionGeneration: attachment.sessionGeneration,
			messageGeneration: attachment.messageGeneration
		}
	}

	anchors.fill: parent
	visible: opacity > 0
	opacity: shown ? 1 : 0
	z: 100 // above everything of the pane

	Behavior on opacity { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }

	Keys.onEscapePressed: event => {
		if (imageActions.menuOpen) {
			imageActions.closeMenu()
			event.accepted = true
			return
		}
		close()
	}
	Keys.onLeftPressed: prev()
	Keys.onRightPressed: next()
	Keys.onPressed: event => {
		if (event.key === Qt.Key_Plus || event.key === Qt.Key_Equal) {
			zoomBy(zoomStep)
			event.accepted = true
		} else if (event.key === Qt.Key_Minus || event.key === Qt.Key_Underscore) {
			zoomBy(1 / zoomStep)
			event.accepted = true
		} else if (event.key === Qt.Key_0) {
			resetView()
			event.accepted = true
		}
	}

	PinchHandler {
		id: pinchHandler
		target: null
		acceptedDevices: PointerDevice.AllDevices
		enabled: lightbox.shown
		// Track centroid deltas ourselves: with target: null, Qt 6 PinchHandler computes
		// activeTranslation = scenePosition - scenePressPosition, which jumps by scenePosition
		// on QNativeGestureEvent because native gestures have no press position.
		property real lastCentroidX: 0
		property real lastCentroidY: 0
		onActiveChanged: {
			if (active) {
				lastCentroidX = centroid.scenePosition.x
				lastCentroidY = centroid.scenePosition.y
			}
		}
		onScaleChanged: delta => {
			if (delta > 0 && delta !== 1.0)
				lightbox.zoomBy(delta)
		}
		onUpdated: {
			if (!active)
				return
			const cx = centroid.scenePosition.x
			const cy = centroid.scenePosition.y
			const dx = cx - lastCentroidX
			const dy = cy - lastCentroidY
			lastCentroidX = cx
			lastCentroidY = cy
			if (lightbox.zoom > 1.0 && (dx !== 0 || dy !== 0)) {
				lightbox.panX += dx
				lightbox.panY += dy
			}
		}
	}

	Rectangle {
		id: scrimRect
		anchors.fill: parent
		color: Qt.rgba(0, 0, 0, lightbox.scrimOpacity)

		HoverHandler {
			blocking: true
			cursorShape: Qt.ArrowCursor
		}
		MouseArea {
			anchors.fill: parent
			hoverEnabled: true
			acceptedButtons: Qt.AllButtons
			preventStealing: true
			onPressed: mouse => mouse.accepted = true
			onClicked: mouse => {
				if (mouse.button !== Qt.LeftButton)
					return
				const p = scrimRect.mapToItem(lightbox, mouse.x, mouse.y)
				if (lightbox.pointOverControls(p))
					return
				if (viewport.contains(scrimRect.mapToItem(viewport, mouse.x, mouse.y)) && stage.contains(scrimRect.mapToItem(stage, mouse.x, mouse.y)))
					return
				lightbox.close()
			}
			onWheel: wheel => {
				const angleX = wheel.angleDelta.x
				const angleY = wheel.angleDelta.y
				const pixelX = wheel.pixelDelta.x
				const pixelY = wheel.pixelDelta.y
				const isCtrl = (wheel.modifiers & Qt.ControlModifier) !== 0
				const hasPhase = wheel.phase !== undefined && wheel.phase !== Qt.NoScrollPhase
				const isTouchpadScroll = !isCtrl && (hasPhase || pixelX !== 0 || pixelY !== 0)
				if (isTouchpadScroll) {
					if (lightbox.zoom > 1.0) {
						const dx = pixelX !== 0 ? pixelX : (angleX / 120) * 48
						const dy = pixelY !== 0 ? pixelY : (angleY / 120) * 48
						lightbox.panX += dx
						lightbox.panY += dy
					}
					wheel.accepted = true
					return
				}
				const delta = pixelY !== 0 ? pixelY : angleY
				if (delta !== 0) {
					const isSmooth = isCtrl || Math.abs(angleY) < 120
					if (isSmooth) {
						const clamped = Math.max(-120, Math.min(120, delta))
						lightbox.zoomBy(Math.exp(clamped / 420))
					} else if (delta > 0) {
						lightbox.zoomBy(lightbox.wheelZoomStep)
					} else {
						lightbox.zoomBy(1 / lightbox.wheelZoomStep)
					}
				}
				wheel.accepted = true
			}
		}
	}

	Item {
		id: viewport
		objectName: "lightboxViewport"
		anchors.fill: parent
		clip: true
		z: 1
		scale: lightbox.shown ? 1 : lightbox.closedScale

		Behavior on scale { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }

		Rectangle {
			id: svgBackdropRect
			objectName: "lightboxSvgBackdrop"
			visible: lightbox.hasSvgBackdrop && mermaidSvg.ready
			x: stage.x
			y: stage.y
			width: stage.width
			height: stage.height
			color: lightbox.svgBackdropColor
		}

		MermaidSvgItem {
			id: mermaidSvg
			objectName: "lightboxMermaidSvg"
			anchors.fill: parent
			visible: lightbox.isMermaidSource
			service: typeof Mermaid !== "undefined" ? Mermaid : null
			sourceUrl: lightbox.isMermaidSource ? lightbox.image.sourceUrl.toString() : ""
			zoom: lightbox.zoom
			panX: lightbox.panX
			panY: lightbox.panY
			fitMarginX: lightbox.fitMarginX
			fitTopMargin: lightbox.fitTopMargin
			fitBottomMargin: lightbox.fitBottomMargin
			onLoadFailed: {
				const failedUrl = sourceUrl
				if (!failedUrl || !failedUrl.startsWith("image://mermaid/svg-v1-"))
					return
				Qt.callLater(function() {
					if (lightbox.shown && lightbox.isMermaidSource && lightbox.image && lightbox.image.sourceUrl.toString() === failedUrl)
						lightbox.close()
				})
			}
		}
		Item {
			id: stage
			objectName: "lightboxStage"
			x: (viewport.width - width) / 2 + lightbox.panX
			y: lightbox.fitCenterY - height / 2 + lightbox.panY
			width: (lightbox.isMermaidSource ? mermaidSvg.baseWidth : picture.width) * lightbox.zoom
			height: (lightbox.isMermaidSource ? mermaidSvg.baseHeight : picture.height) * lightbox.zoom

			// Not enlarged past its own size at 1x, one picture pixel to one device pixel.
			Image {
				id: picture
				anchors.centerIn: parent
				visible: !lightbox.isMermaidSource
				width: Math.min(lightbox.fitWidth, implicitWidth / Math.max(1, Screen.devicePixelRatio))
				height: Math.min(lightbox.fitHeight, implicitHeight / Math.max(1, Screen.devicePixelRatio))
				scale: lightbox.zoom
				asynchronous: true
				fillMode: Image.PreserveAspectFit
				smooth: lightbox.zoom !== 1.0
				source: {
					const current = lightbox.image
					if (!current || lightbox.isMermaidSource)
						return ""
					if (current.sourceUrl)
						return current.sourceUrl
					if (!current.id || (current.preview && !lightbox.viewTicket))
						return ""
					const url = "image://chatimage/" + lightbox.sessionId + "/" + current.id
					const serial = lightbox.retrySerial
					if (!current.preview)
						return attachment.errorCode ? "" : url + (serial > 0 ? "?refresh=" + serial : "")
					return url + "?view=" + lightbox.viewTicket + (serial > 0 ? "&retry=" + serial : (serial < 0 ? "&refresh=" + -serial : ""))
				}
				cache: false
			}

			MouseArea {
				id: panArea
				anchors.fill: parent
				hoverEnabled: true
				acceptedButtons: Qt.AllButtons
				preventStealing: true
				enabled: !pinchHandler.active
				cursorShape: lightbox.zoom > 1.0 ? (pressed ? Qt.ClosedHandCursor : Qt.OpenHandCursor) : Qt.ArrowCursor
				property real lastX: 0
				property real lastY: 0

				onPressed: mouse => {
					if (pinchHandler.active || lightbox.pointOverControls(panArea.mapToItem(lightbox, mouse.x, mouse.y))) {
						mouse.accepted = false
						return
					}
					mouse.accepted = true
					if (mouse.button !== Qt.LeftButton)
						return
					const pt = panArea.mapToItem(viewport, mouse.x, mouse.y)
					lastX = pt.x
					lastY = pt.y
				}
				onPositionChanged: mouse => {
					if (!pressed || (mouse.buttons & Qt.LeftButton) === 0 || pinchHandler.active || lightbox.zoom <= 1.0)
						return
					const pt = panArea.mapToItem(viewport, mouse.x, mouse.y)
					lightbox.panX += pt.x - lastX
					lightbox.panY += pt.y - lastY
					lastX = pt.x
					lastY = pt.y
				}
				onClicked: mouse => {
					if (mouse.button !== Qt.RightButton)
						return
					if (pinchHandler.active || lightbox.pointOverControls(panArea.mapToItem(lightbox, mouse.x, mouse.y)))
						return
					if (!viewport.contains(panArea.mapToItem(viewport, mouse.x, mouse.y)))
						return
					if (!lightbox.pointInPaintedImage(mouse.x, mouse.y))
						return
					const source = lightbox.currentExportSource()
					if (!source)
						return
					const capturedIndex = lightbox.currentIndex
					const capturedImage = lightbox.image
					const capturedSessionId = lightbox.sessionId
					const capturedTicket = lightbox.viewTicket
					imageActions.openAt(lightbox, panArea.mapToItem(lightbox, mouse.x, mouse.y), source, () => {
						if (!lightbox.shown || lightbox.image !== capturedImage || lightbox.currentIndex !== capturedIndex
							|| lightbox.sessionId !== capturedSessionId || lightbox.viewTicket !== capturedTicket)
							return false
						return lightbox.isMermaidSource ? mermaidSvg.ready : picture.status === Image.Ready
					})
				}
				onDoubleClicked: mouse => {
					if (mouse.button !== Qt.LeftButton)
						return
					if (Math.abs(lightbox.zoom - 1.0) > 0.01)
						lightbox.resetView()
					else
						lightbox.setZoom(lightbox.doubleClickZoom)
				}
			}
		}
	}

	Text {
		textFormat: Text.PlainText
		z: 10
		anchors.centerIn: parent
		visible: !!lightbox.image && lightbox.image.preview === true && picture.status === Image.Loading
		text: qsTr("Loading…")
		color: "white"
		font.pixelSize: Theme.fontSize
	}

	TextButton {
		id: retryButton
		objectName: "lightboxRetryButton"
		z: 10
		anchors.centerIn: parent
		visible: !!lightbox.image && !lightbox.isExternalSource && (attachment.errorCode !== "" || picture.status === Image.Error)
		activeFocusOnTab: visible
		text: lightbox.image && lightbox.image.preview ? qsTr("Preview unavailable · Retry")
			: attachment.errorCode === "attachment_missing" ? qsTr("Attachment not found · Retry")
			: attachment.errorCode === "attachment_damaged" ? qsTr("Image damaged · Retry") : qsTr("Image unavailable · Retry")
		Rectangle { anchors.fill: parent; z: -1; radius: Theme.radiusSmall; color: Theme.surface }
		Keys.onReturnPressed: clicked()
		Keys.onSpacePressed: clicked()
		onClicked: {
			if (!visible)
				return
			if (attachment.errorCode)
				attachment.errorCode = ""
			else
				lightbox.retrySerial = Math.abs(lightbox.retrySerial) + 1
		}
	}

	CircleButton {
		id: prevButton
		objectName: "lightboxPrevButton"
		z: 10
		anchors { left: parent.left; leftMargin: lightbox.navMargin; verticalCenter: parent.verticalCenter }
		visible: lightbox.hasMultiple
		Accessible.name: qsTr("Previous image")
		onClicked: lightbox.prev()

		Chevron {
			anchors.centerIn: parent
			rotation: 180
			color: Theme.text
		}
	}

	CircleButton {
		id: nextButton
		objectName: "lightboxNextButton"
		z: 10
		anchors { right: parent.right; rightMargin: lightbox.navMargin; verticalCenter: parent.verticalCenter }
		visible: lightbox.hasMultiple
		Accessible.name: qsTr("Next image")
		onClicked: lightbox.next()

		Chevron {
			anchors.centerIn: parent
			rotation: 0
			color: Theme.text
		}
	}

	Rectangle {
		id: zoomToolbar
		objectName: "lightboxZoomToolbar"
		z: 10
		anchors { horizontalCenter: parent.horizontalCenter; bottom: captionPill.top; bottomMargin: lightbox.toolbarBottomGap }
		width: toolbarRow.implicitWidth + 12
		height: lightbox.toolbarHeight
		radius: height / 2
		color: Theme.surface
		border.color: Theme.border
		HoverHandler { blocking: true }
		MouseArea {
			anchors.fill: parent
			hoverEnabled: true
			acceptedButtons: Qt.AllButtons
			preventStealing: true
			onPressed: mouse => mouse.accepted = true
			onWheel: wheel => wheel.accepted = true
		}

		Row {
			id: toolbarRow
			anchors.centerIn: parent
			spacing: 4

			IconButton {
				objectName: "lightboxZoomOutButton"
				buttonSize: 28
				iconName: "minus"
				iconSize: 16
				enabled: lightbox.zoom > lightbox.minZoom
				opacity: enabled ? 1 : Theme.disabledOpacity
				tooltipText: qsTr("Zoom out")
				Accessible.name: qsTr("Zoom out")
				onClicked: lightbox.zoomBy(1 / lightbox.zoomStep)
			}

			TextButton {
				objectName: "lightboxZoomResetButton"
				anchors.verticalCenter: parent.verticalCenter
				text: Math.round(lightbox.zoom * 100) + "%"
				Accessible.name: qsTr("Reset zoom")
				onClicked: lightbox.resetView()
			}

			IconButton {
				objectName: "lightboxZoomInButton"
				buttonSize: 28
				iconName: "plus"
				iconSize: 16
				enabled: lightbox.zoom < lightbox.maxZoom
				opacity: enabled ? 1 : Theme.disabledOpacity
				tooltipText: qsTr("Zoom in")
				Accessible.name: qsTr("Zoom in")
				onClicked: lightbox.zoomBy(lightbox.zoomStep)
			}
		}
	}

	Rectangle {
		id: captionPill
		objectName: "lightboxCaptionPill"
		z: 10
		visible: lightbox.captionText !== ""
		anchors { horizontalCenter: parent.horizontalCenter; bottom: parent.bottom; bottomMargin: lightbox.margin / 2 }
		width: Math.min(parent.width - 2 * lightbox.navMargin, caption.implicitWidth + 20)
		height: Math.max(lightbox.captionHeight, caption.implicitHeight + 6)
		radius: height / 2
		color: Qt.rgba(0, 0, 0, 0.56)

		Text {
			id: caption
			objectName: "lightboxCaption"
			textFormat: Text.PlainText
			anchors.centerIn: parent
			width: Math.min(implicitWidth, parent.width - 20)
			elide: Text.ElideMiddle
			text: lightbox.captionText
			color: Qt.rgba(1, 1, 1, 0.92)
			font.pixelSize: Theme.smallFontSize
		}
	}

	IconButton {
		id: closeButton
		objectName: "lightboxCloseButton"
		z: 10
		anchors { top: parent.top; right: parent.right; margins: 12 }
		iconName: "close"
		Accessible.name: qsTr("Close")
		onClicked: lightbox.close()
	}

	Rectangle {
		id: exportStatusPill
		objectName: "lightboxExportStatus"
		z: 10
		visible: lightbox.shown && (imageActions.errorText !== "" || imageActions.noticeText !== "")
		anchors { horizontalCenter: parent.horizontalCenter; bottom: zoomToolbar.top; bottomMargin: 10 }
		width: Math.min(parent.width - 2 * lightbox.navMargin, exportStatusText.implicitWidth + 24)
		height: Math.max(28, exportStatusText.implicitHeight + 10)
		radius: height / 2
		color: Theme.surface
		border.color: imageActions.errorText !== "" ? Theme.danger : Theme.border

		Text {
			id: exportStatusText
			objectName: "lightboxExportStatusText"
			textFormat: Text.PlainText
			anchors.centerIn: parent
			width: Math.min(implicitWidth, parent.width - 20)
			elide: Text.ElideRight
			text: imageActions.errorText !== "" ? imageActions.errorText : imageActions.noticeText
			color: imageActions.errorText !== "" ? Theme.dangerText : Theme.text
			font.pixelSize: Theme.smallFontSize
		}
	}

	ImageActions {
		id: imageActions
		overLightbox: true
		onMenuClosed: if (lightbox.shown) lightbox.forceActiveFocus()
	}
}
