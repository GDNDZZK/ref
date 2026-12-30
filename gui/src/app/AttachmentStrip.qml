pragma ComponentBehavior: Bound
import QtQuick
import RefGui

// The images attached to the prompt: square thumbnails in a row that scrolls sideways when
// full. Each has a remove button that shows on hover.
ListView {
	id: strip

	readonly property int thumbSize: 56
	readonly property int thumbGap: 8
	readonly property int attachmentRemoveSize: 18
	readonly property int crossSize: 8
	readonly property real crossStroke: 1.5
	readonly property real removeBackgroundOpacity: 0.85
	readonly property real enterScale: 0.8
	readonly property int removeInset: 4
	readonly property int tipDelay: 600
	readonly property real hoverDim: 0.12
	readonly property int cornerIcon: 20
	// data:image/... URLs are not treated as scalable by Qt, so sourceSize must include Screen.devicePixelRatio.
	function scaledPx(n) { return Math.max(1, Math.round(n * (Screen.devicePixelRatio || 1) * UiScale.factor)) }

	signal removeRequested(int row)
	signal previewRequested(int row)

	implicitHeight: thumbSize
	orientation: ListView.Horizontal
	spacing: thumbGap
	interactive: contentWidth > width
	clip: true
	boundsBehavior: Flickable.StopAtBounds

	delegate: Item {
		id: thumb

		required property int index
		required property string name
		required property string source

		width: strip.thumbSize
		height: strip.thumbSize

		Rectangle {
			id: frame
			anchors.fill: parent
			radius: Theme.radius
			color: Theme.surfaceHover
			clip: true

			// Grab only the cropped photo. The frame clips the original out of view.
			Image {
				id: photo
				width: frame.width
				height: frame.height
				x: frame.width
				y: 0
				clip: true
				source: thumb.source
				fillMode: Image.PreserveAspectCrop
				asynchronous: true
				sourceSize: Qt.size(strip.scaledPx(strip.thumbSize), strip.scaledPx(strip.thumbSize))
			}

			Canvas {
				id: crop
				width: strip.scaledPx(strip.thumbSize)
				height: width
				transformOrigin: Item.TopLeft
				scale: frame.width / width
				renderTarget: Canvas.Image
				contextType: "2d"
				antialiasing: true
				smooth: true

				property bool live: false
				property int revision: 0
				property var flight: null
				property var snapshot: null // Keep the grab URL valid until unloadImage.
				property string imageKey: ""
				property string phase: "idle"

				readonly property var hostWindow: Window.window
				readonly property bool windowVisible: !!hostWindow && hostWindow.visible
				readonly property real rounding: frame.radius
				readonly property size paintedSize: Qt.size(photo.paintedWidth, photo.paintedHeight)
				readonly property bool photoReady: photo.status === Image.Ready && paintedSize.width > 0 && paintedSize.height > 0
				readonly property bool canPaint: live && visible && available && !!context
				readonly property bool canGrab: canPaint && windowVisible && photoReady && width > 0 && frame.width > 0

				function repaint(): void {
					if (canPaint)
						crop.requestPaint()
				}

				function releaseImage(): void {
					const oldKey = imageKey
					imageKey = ""
					if (oldKey)
						crop.unloadImage(oldKey)
					snapshot = null
				}

				function invalidate(): void {
					if (!live)
						return
					++revision
					phase = "idle"
					crop.releaseImage()
					crop.repaint()
					// A grab can't be cancelled. Its callback will retry with the latest bindings.
					if (!flight)
						Qt.callLater(crop.startGrab)
				}

				function startGrab(): void {
					if (!canGrab || flight || phase !== "idle")
						return

					const ticket = { owner: crop, revision: revision, size: width }
					flight = ticket
					phase = "grabbing"
					const accepted = photo.grabToImage(result => {
						if (ticket.owner)
							ticket.owner.acceptGrab(ticket, result)
					}, Qt.size(ticket.size, ticket.size))
					if (!accepted) {
						ticket.owner = null
						flight = null
						phase = "rejected"
					}
				}

				function acceptGrab(ticket: var, result: var): void {
					if (flight !== ticket)
						return
					flight = null
					ticket.owner = null
					if (ticket.revision !== revision || ticket.size !== width || !canGrab) {
						phase = "idle"
						Qt.callLater(crop.startGrab)
						return
					}

					snapshot = result
					imageKey = result && result.url ? result.url.toString() : ""
					if (!imageKey) {
						snapshot = null
						phase = "empty"
						return
					}

					phase = "loading"
					crop.loadImage(imageKey)
					crop.checkLoad()
				}

				// imageLoaded doesn't identify the request. Check only the current key.
				function checkLoad(): void {
					if (!live || phase !== "loading" || !imageKey)
						return
					if (crop.isImageError(imageKey)) {
						phase = "loaderror"
						crop.releaseImage()
						crop.repaint()
					} else if (crop.isImageLoaded(imageKey)) {
						phase = "loaded"
						crop.repaint()
					}
				}

				Component.onCompleted: {
					live = true
					crop.invalidate()
				}
				Component.onDestruction: {
					live = false
					++revision
					if (flight)
						flight.owner = null
					flight = null
					crop.releaseImage()
				}

				Connections {
					target: photo
					function onSourceChanged() { crop.invalidate() }
					function onStatusChanged() { crop.invalidate() }
					function onSourceSizeChanged() { crop.invalidate() }
				}
				onPaintedSizeChanged: crop.invalidate()
				onWidthChanged: crop.invalidate()
				onHostWindowChanged: crop.invalidate()
				onWindowVisibleChanged: crop.invalidate()
				onVisibleChanged: crop.invalidate()
				onAvailableChanged: crop.invalidate()
				onContextChanged: crop.invalidate()
				onRoundingChanged: crop.repaint()
				onImageLoaded: crop.checkLoad()

				onPaint: {
					if (!canPaint)
						return
					const ctx = crop.context
					ctx.setTransform(1, 0, 0, 1, 0, 0)
					ctx.clearRect(0, 0, width, height)

					const loaded = phase === "loaded" || phase === "drawn"
					if (!canGrab || !loaded || !crop.isImageLoaded(imageKey))
						return
					const r = rounding * width / frame.width
					ctx.save()
					try {
						ctx.beginPath()
						ctx.roundedRect(0, 0, width, height, r, r)
						ctx.clip()
						// Compensate for the grab URL's DPR in drawImage, not in the clip.
						const dpr = Screen.devicePixelRatio || 1
						ctx.drawImage(imageKey, 0, 0, width * dpr, height * dpr)
					} finally {
						ctx.restore()
					}
					phase = "drawn"
				}
			}

			Rectangle {
				anchors.fill: parent
				radius: frame.radius
				color: Qt.rgba(0, 0, 0, hover.hovered ? strip.hoverDim : 0)
				border.color: Theme.border

				Behavior on color { ColorAnimation { duration: Motion.quick; easing.type: Motion.ease } }

				Icon {
					anchors { right: parent.right; bottom: parent.bottom; margins: 4 }
					size: strip.cornerIcon
					name: "maximize"
					color: "white"
					opacity: hover.hovered ? 1 : 0

					Behavior on opacity { NumberAnimation { duration: Motion.quick; easing.type: Motion.ease } }
				}
			}

			MouseArea {
				id: previewArea
				objectName: "attachmentPreviewArea"
				anchors.fill: parent
				hoverEnabled: true
				cursorShape: Qt.PointingHandCursor
				onClicked: strip.previewRequested(thumb.index)
			}
		}

		HoverHandler {
			id: hover
		}

		Rectangle {
			id: remove
			readonly property bool shown: hover.hovered || removeMouse.pressed
			z: 1
			anchors { top: parent.top; right: parent.right; margins: strip.removeInset }
			width: strip.attachmentRemoveSize
			height: strip.attachmentRemoveSize
			radius: width / 2
			color: Theme.background
			opacity: shown ? strip.removeBackgroundOpacity : 0
			visible: opacity > 0

			Behavior on opacity { NumberAnimation { duration: Motion.quick; easing.type: Motion.ease } }

			// Two bars make the cross. A Shape here is drawn outside the clip of the strip when a thumbnail is cut
			// at its edge inside a rounded frame, with every renderer.
			Repeater {
				model: [45, -45]

				Rectangle {
					required property int modelData
					anchors.centerIn: parent
					width: strip.crossSize * Math.SQRT2 + strip.crossStroke // the diagonal and the round ends
					height: strip.crossStroke
					radius: height / 2
					rotation: modelData
					antialiasing: true
					color: Theme.text
				}
			}

			MouseArea {
				id: removeMouse
				objectName: "attachmentRemoveArea"
				anchors.fill: parent
				hoverEnabled: true
				cursorShape: Qt.PointingHandCursor
				onClicked: strip.removeRequested(thumb.index)
			}
			Accessible.role: Accessible.Button
			Accessible.name: qsTr("Remove %1").arg(thumb.name)
			Accessible.onPressAction: strip.removeRequested(thumb.index)
		}

		PlainToolTip {
			visible: hover.hovered
			text: thumb.name
			delay: strip.tipDelay
		}
	}

	add: Transition {
		ParallelAnimation {
			NumberAnimation { property: "opacity"; from: 0; to: 1; duration: Motion.standard; easing.type: Motion.ease }
			NumberAnimation { property: "scale"; from: strip.enterScale; to: 1; duration: Motion.standard; easing.type: Motion.ease }
		}
	}
	remove: Transition {
		ParallelAnimation {
			NumberAnimation { property: "opacity"; to: 0; duration: Motion.quick; easing.type: Motion.ease }
			NumberAnimation { property: "scale"; to: strip.enterScale; duration: Motion.quick; easing.type: Motion.ease }
		}
	}
	// A thumbnail displaced while it enters is not finished by the add transition: it ends at full opacity and scale here.
	displaced: Transition {
		NumberAnimation { properties: "x"; duration: Motion.standard; easing.type: Motion.ease }
		NumberAnimation { property: "opacity"; to: 1; duration: Motion.standard; easing.type: Motion.ease }
		NumberAnimation { property: "scale"; to: 1; duration: Motion.standard; easing.type: Motion.ease }
	}
}
