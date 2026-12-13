pragma ComponentBehavior: Bound

import QtQuick
import RefGui

// Single-row horizontal query bar for search tools (`grep`, `find`): shows an icon, the
// untruncated query expression with one-click copy, and inline filter metadata, scrolling
// sideways when wider than the card.
Rectangle {
	id: box

	property string pattern: ""
	property string iconName: "search"
	property var items: []

	readonly property bool hasPattern: pattern !== ""
	readonly property bool hasItems: items.length > 0
	readonly property int boxHeight: 30
	readonly property int horizontalPadding: 10
	readonly property int copyReserve: 28
	readonly property int fadeWidth: 16

	visible: hasPattern || hasItems
	height: boxHeight
	radius: Theme.radiusSmall
	color: Theme.codeBackground
	border.width: 1
	border.color: Qt.alpha(Theme.border, 0.7)
	clip: true

	Flickable {
		id: flick
		objectName: "queryBoxFlick"
		anchors.fill: parent
		clip: true
		boundsBehavior: Flickable.StopAtBounds
		flickableDirection: Flickable.HorizontalFlick
		interactive: contentWidth > width
		contentWidth: Math.max(width, contentRow.implicitWidth + box.horizontalPadding * 2 + (box.hasPattern ? box.copyReserve : 0))
		contentHeight: height
		onContentWidthChanged: contentX = Math.max(0, Math.min(contentX, Math.max(0, contentWidth - width)))
		onWidthChanged: contentX = Math.max(0, Math.min(contentX, Math.max(0, contentWidth - width)))

		function handleWheel(event) {
			const hasHorizontal = event.pixelDelta.x !== 0 || event.angleDelta.x !== 0
			const isShift = (event.modifiers & Qt.ShiftModifier) !== 0
			let delta = 0
			let isPixel = false
			if (event.pixelDelta.x !== 0) {
				delta = event.pixelDelta.x
				isPixel = true
			} else if (event.angleDelta.x !== 0) {
				delta = event.angleDelta.x
			} else if (isShift || event.angleDelta.y !== 0) {
				delta = event.angleDelta.y
			}
			if (delta === 0) {
				event.accepted = false
				return
			}
			const maxX = Math.max(0, flick.contentWidth - flick.width)
			const step = isPixel ? -delta : -delta / 120 * 48
			const nextX = Math.max(0, Math.min(maxX, flick.contentX + step))
			if (hasHorizontal || isShift) {
				flick.contentX = nextX
				event.accepted = true
			} else if (nextX !== flick.contentX) {
				flick.contentX = nextX
				event.accepted = true
			} else {
				event.accepted = false
			}
		}

		WheelHandler {
			target: null
			orientation: Qt.Horizontal
			enabled: flick.contentWidth > flick.width
			acceptedDevices: PointerDevice.Mouse | PointerDevice.TouchPad
			onWheel: event => flick.handleWheel(event)
		}

		WheelHandler {
			target: null
			orientation: Qt.Vertical
			enabled: flick.contentWidth > flick.width
			acceptedDevices: PointerDevice.Mouse | PointerDevice.TouchPad
			onWheel: event => {
				if (event.pixelDelta.x === 0 && event.angleDelta.x === 0)
					flick.handleWheel(event)
			}
		}

		Row {
			id: contentRow
			x: box.horizontalPadding
			anchors.verticalCenter: parent.verticalCenter
			spacing: 8

			Icon {
				anchors.verticalCenter: parent.verticalCenter
				visible: box.iconName !== ""
				name: box.iconName
				size: 16
				color: Theme.textMuted
			}

			Text {
				id: patternText
				objectName: "queryPatternText"
				textFormat: Text.PlainText
				anchors.verticalCenter: parent.verticalCenter
				visible: box.hasPattern
				text: box.pattern
				color: Theme.accentText
				font.family: Theme.monoFamily
				font.pixelSize: Theme.smallFontSize
				font.weight: Font.Medium
			}

			Repeater {
				model: box.items

				delegate: Row {
					id: metaEntry

					required property var modelData
					required property int index

					anchors.verticalCenter: parent.verticalCenter
					spacing: 8

					Text {
						textFormat: Text.PlainText
						anchors.verticalCenter: parent.verticalCenter
						visible: box.hasPattern || metaEntry.index > 0
						text: "\u00b7"
						color: Qt.alpha(Theme.textMuted, 0.6)
						font.pixelSize: Theme.smallFontSize
					}

					Row {
						id: kvItem
						objectName: !metaEntry.modelData.flag ? (metaEntry.modelData.objectName ?? "") : ""
						anchors.verticalCenter: parent.verticalCenter
						visible: !metaEntry.modelData.flag
						spacing: 4

						readonly property string keyText: metaEntry.modelData.key ?? ""
						readonly property string valueText: metaEntry.modelData.value ?? ""

						Text {
							textFormat: Text.PlainText
							anchors.verticalCenter: parent.verticalCenter
							text: kvItem.keyText
							color: Theme.textMuted
							font.pixelSize: Theme.microFontSize
						}
						Text {
							textFormat: Text.PlainText
							anchors.verticalCenter: parent.verticalCenter
							text: kvItem.valueText
							color: Theme.text
							font.family: Theme.monoFamily
							font.pixelSize: Theme.smallFontSize
						}
					}

					Rectangle {
						id: flagItem
						objectName: metaEntry.modelData.flag === true ? (metaEntry.modelData.objectName ?? "") : ""
						anchors.verticalCenter: parent.verticalCenter
						visible: metaEntry.modelData.flag === true
						height: 18
						width: flagLabel.implicitWidth + 10
						radius: 4
						color: Qt.alpha(Theme.accent, 0.12)

						readonly property string labelText: metaEntry.modelData.label ?? ""

						Text {
							id: flagLabel
							textFormat: Text.PlainText
							anchors.centerIn: parent
							text: flagItem.labelText
							color: Theme.accentText
							font.pixelSize: Theme.microFontSize
						}
					}
				}
			}
		}
	}

	Rectangle {
		anchors { left: parent.left; top: parent.top; bottom: parent.bottom; margins: 1 }
		width: box.fadeWidth
		visible: flick.contentX > 1
		enabled: false
		gradient: Gradient {
			orientation: Gradient.Horizontal
			GradientStop { position: 0; color: Theme.codeBackground }
			GradientStop { position: 1; color: Qt.alpha(Theme.codeBackground, 0) }
		}
	}

	Rectangle {
		anchors { right: parent.right; top: parent.top; bottom: parent.bottom; margins: 1 }
		width: box.fadeWidth
		visible: flick.contentX < flick.contentWidth - flick.width - 1
		enabled: false
		gradient: Gradient {
			orientation: Gradient.Horizontal
			GradientStop { position: 0; color: Qt.alpha(Theme.codeBackground, 0) }
			GradientStop { position: 1; color: Theme.codeBackground }
		}
	}

	Rectangle {
		anchors { right: parent.right; top: parent.top; bottom: parent.bottom; margins: 1 }
		width: copyButton.width + 12
		visible: copyButton.visible
		opacity: copyButton.opacity
		enabled: false
		gradient: Gradient {
			orientation: Gradient.Horizontal
			GradientStop { position: 0; color: Qt.alpha(Theme.codeBackground, 0) }
			GradientStop { position: 0.35; color: Theme.codeBackground }
			GradientStop { position: 1; color: Theme.codeBackground }
		}
	}

	HoverCopyButton {
		id: copyButton
		objectName: "queryCopyButton"
		anchors { right: parent.right; verticalCenter: parent.verticalCenter; rightMargin: 3 }
		visible: box.hasPattern
		hoverTarget: box
		text: box.pattern
	}
}
