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

			// Keep the decoder visible but outside the frame clip, including any crop overflow.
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

			// Item.clip is rectangular. Draw the decoded image only inside the frame's rounded path.
			Canvas {
				id: crop
				readonly property real rounding: frame.radius
				readonly property real imageWidth: photo.paintedWidth
				readonly property real imageHeight: photo.paintedHeight

				width: strip.scaledPx(strip.thumbSize)
				height: width
				transformOrigin: Item.TopLeft
				scale: frame.width / width
				renderTarget: Canvas.Image
				contextType: "2d"
				antialiasing: true
				smooth: true

				function repaint(): void {
					if (available && visible && context)
						crop.requestPaint()
				}

				Component.onCompleted: crop.repaint()
				onAvailableChanged: crop.repaint()
				onContextChanged: crop.repaint()
				onVisibleChanged: crop.repaint()
				onWidthChanged: crop.repaint()
				onRoundingChanged: crop.repaint()
				onImageWidthChanged: crop.repaint()
				onImageHeightChanged: crop.repaint()

				Connections {
					target: photo
					function onSourceChanged() { crop.repaint() }
					function onStatusChanged() { crop.repaint() }
				}

				onPaint: {
					const ctx = crop.context
					if (!ctx)
						return

					ctx.setTransform(1, 0, 0, 1, 0, 0)
					ctx.clearRect(0, 0, width, height)

					const w = imageWidth
					const h = imageHeight
					const s = frame.width
					if (photo.status !== Image.Ready || w <= 0 || h <= 0 || s <= 0)
						return

					const pixelScale = width / s
					ctx.save()
					ctx.scale(pixelScale, pixelScale)
					ctx.beginPath()
					ctx.roundedRect(0, 0, s, s, rounding, rounding)
					ctx.clip()
					ctx.drawImage(photo, (s - w) / 2, (s - h) / 2, w, h)
					ctx.restore()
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
