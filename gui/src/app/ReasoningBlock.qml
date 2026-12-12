pragma ComponentBehavior: Bound
// Adapted from an early version of LightBlueCube/qutie
import QtQuick
import RefGui

// The model's reasoning: open while it streams, folded away once it ends.
Block {
	id: block

	required rawContent
	required property bool expanded
	property bool ready: false

	folding: foldAnim.running
	defaultBottomGap: Theme.reasoningGap
	Component.onCompleted: ready = true

	Item {
		width: block.columnWidth
		height: header.height + body.height

		// Stays in view while the thoughts scroll past under it (Block.pinOffset).
		Item {
			id: header

			readonly property int pinnedBottomPadding: 4
			readonly property real offset: block.pinOffset(height)

			y: offset
			z: 1 // above the thoughts
			width: headerRow.width
			height: headerRow.implicitHeight

			// Bottom border under the pinned header; bodyViewport clips thoughts below it so stale opacity never bleeds through.
			Rectangle {
				y: parent.height + header.pinnedBottomPadding - 1
				width: block.columnWidth
				height: 1
				color: Theme.border
				visible: header.offset > 0
			}

			Row {
				id: headerRow
				spacing: 6
				Chevron {
					anchors.verticalCenter: parent.verticalCenter
					rotation: block.expanded ? 90 : 0
					Behavior on rotation { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }
				}

				Text {
					textFormat: Text.PlainText
					id: title
					anchors.verticalCenter: parent.verticalCenter
					text: block.streaming ? qsTr("Thinking") : qsTr("Thought")
					color: Theme.textMuted
					font.pixelSize: Theme.captionFontSize

					Pulse {
						target: title
						running: block.streaming
						period: Motion.calmPulse
					}
				}
			}

			HoverHandler { cursorShape: Qt.PointingHandCursor }
			TapHandler {
				onTapped: {
					if (block.expanded && header.offset > 0)
						block.holdHeader(header.height)
					block.toggleExpanded()
				}
			}
		}

		// Clips thoughts below the pinned header so stale opacity never lets them bleed through it.
		Item {
			id: bodyViewport

			readonly property real clipTop: header.offset > 0 ? header.offset + header.pinnedBottomPadding : 0

			y: header.height + clipTop
			width: parent.width
			height: Math.max(0, body.height - clipTop)
			clip: true

			Item {
				id: body

				readonly property int topGap: 4
				property bool bodyLoaded: false
				property real openProgress: block.expanded && bodyLoaded ? 1 : 0
				readonly property real contentHeight: bodyLoader.item ? (bodyLoader.item as Item).height : 0

				y: -bodyViewport.clipTop
				width: parent.width
				height: openProgress === 1 ? contentHeight : Math.round(contentHeight * openProgress)
				clip: true

				Behavior on openProgress {
					enabled: block.ready
					NumberAnimation {
						id: foldAnim
						duration: Motion.standard
						easing.type: Motion.ease
						onRunningChanged: if (!running) block.releaseHeader()
					}
				}

				Loader {
					id: bodyLoader
					width: parent.width
					active: block.expanded || body.openProgress > 0

					sourceComponent: Item {
						width: bodyLoader.width
						height: thoughts.height + body.topGap

						Rectangle {
							x: 5
							y: body.topGap
							width: 2
							height: thoughts.height
							radius: 1
							color: Theme.border
						}

						ProseText {
							id: thoughts
							x: 18
							y: body.topGap
							width: parent.width - x
							streaming: block.streaming
							textFormat: TextEdit.MarkdownText
							text: block.content
							rawMarkdown: block.rawContent
							color: Theme.textMuted
							font.pixelSize: Theme.secondaryFontSize
						}
					}
					onLoaded: {
						if (!block.ready) {
							body.bodyLoaded = true
							return
						}
						Qt.callLater(() => {
							if (!bodyLoader || !bodyLoader.item || !block || !block.expanded)
								return
							body.bodyLoaded = true
						})
					}
					onActiveChanged: if (!active) body.bodyLoaded = false
				}
			}
		}
	}
}
