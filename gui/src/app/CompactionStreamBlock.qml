pragma ComponentBehavior: Bound
import QtQuick
import RefGui

// Live streaming progress of a context compaction call: open while active,
// replaced by the folded Context compacted divider once finished.
Item {
	id: root

	property var session: null
	property bool userCollapsed: false

	readonly property bool shown: session ? Boolean(session.compactingActive) : false
	readonly property bool expanded: shown && !userCollapsed
	readonly property bool retrying: session ? session.activity === Activity.retrying : false
	readonly property int retryAttempt: session ? (session.retryAttempt ?? 0) : 0
	readonly property double retryAt: session ? (session.retryAt ?? 0) : 0
	readonly property string retryError: session ? (session.retryError ?? "") : ""
	readonly property string modelName: session ? (session.compactingModel ?? "") : ""
	readonly property string noteText: session ? (session.compactingNote ?? "") : ""
	readonly property string reasoningText: session ? (session.compactingReasoning ?? "") : ""
	readonly property string summaryText: session ? (session.compactingText ?? "") : ""
	readonly property string retryHeadline: retrying
		? qsTr("Retrying in %1 (attempt %2): %3")
			.arg(Format.countdown(retryAt - ticker.now))
			.arg(retryAttempt)
			.arg(ToolInfo.firstLine(retryError))
		: ""

	visible: shown
	height: shown ? card.height : 0
	onShownChanged: if (shown) userCollapsed = false

	Ticker {
		id: ticker
		interval: Format.msPerSecond / 4
		running: root.shown && root.retrying
	}

	Rectangle {
		id: card

		width: root.width
		height: cardColumn.implicitHeight + 2 * 10
		radius: Theme.radius
		color: Theme.surface
		border.color: root.retrying ? Theme.warningBorder : Theme.border

		Column {
			id: cardColumn

			x: 12
			y: 10
			width: parent.width - 24
			spacing: root.expanded ? 8 : 0

			Item {
				id: header

				width: parent.width
				height: 24

				Row {
					id: headerLeft
					anchors { left: parent.left; verticalCenter: parent.verticalCenter }
					width: parent.width - (modelText.visible ? modelText.width + 8 : 0)
					spacing: 6
					clip: true

					Chevron {
						anchors.verticalCenter: parent.verticalCenter
						rotation: root.expanded ? 90 : 0
						Behavior on rotation { NumberAnimation { duration: Motion.standard; easing.type: Motion.ease } }
					}

					Rectangle {
						id: pulseDot
						anchors.verticalCenter: parent.verticalCenter
						visible: !root.retrying
						width: Theme.statusDotSize
						height: Theme.statusDotSize
						radius: width / 2
						color: Theme.accent

						Pulse {
							target: pulseDot
							running: root.shown && !root.retrying
							period: Motion.calmPulse
						}
					}

					Icon {
						anchors.verticalCenter: parent.verticalCenter
						visible: root.retrying
						name: "retry"
						size: 16
						color: Theme.warningText
					}

					ShimmerText {
						anchors.verticalCenter: parent.verticalCenter
						visible: !root.retrying
						label: qsTr("Compacting context\u2026")
						color: Theme.accentText
						running: root.shown && !root.retrying
						font.pixelSize: Theme.captionFontSize
					}

					Text {
						anchors.verticalCenter: parent.verticalCenter
						visible: root.retrying
						textFormat: Text.PlainText
						text: qsTr("Compaction retrying\u2026")
						color: Theme.warningText
						font.pixelSize: Theme.captionFontSize
						font.bold: true
					}
				}

				Text {
					id: modelText

					anchors { right: parent.right; verticalCenter: parent.verticalCenter }
					visible: root.modelName !== ""
					textFormat: Text.PlainText
					text: root.modelName
					color: Theme.textMuted
					font.pixelSize: Theme.smallFontSize
					elide: Text.ElideMiddle
					width: Math.min(implicitWidth, parent.width * 0.4)
				}

				HoverHandler { cursorShape: Qt.PointingHandCursor }
				TapHandler { onTapped: root.userCollapsed = !root.userCollapsed }
			}

			Item {
				id: body

				width: parent.width
				height: root.expanded ? bodyContent.implicitHeight : 0
				visible: height > 0
				clip: true

				Behavior on height {
					NumberAnimation { duration: Motion.standard; easing.type: Motion.ease }
				}

				Item {
					id: bodyContent

					width: parent.width
					implicitHeight: contentCol.implicitHeight + 2

					Rectangle {
						x: 4
						width: 2
						height: contentCol.implicitHeight
						radius: 1
						color: root.retrying ? Theme.warning : Theme.accent
					}

					Column {
						id: contentCol

						x: 16
						width: parent.width - x
						spacing: 6

						Rectangle {
							visible: root.retrying
							width: parent.width
							height: retryRow.implicitHeight + 12
							radius: Theme.radiusSmall
							color: Theme.warningSurface
							border.color: Theme.warningBorder

							Row {
								id: retryRow
								x: 8
								y: 6
								width: parent.width - 16
								spacing: 8

								Text {
									width: parent.width - retryNowBtn.width - 8
									anchors.verticalCenter: parent.verticalCenter
									textFormat: Text.PlainText
									wrapMode: Text.Wrap
									text: root.retryHeadline
									color: Theme.warningText
									font.pixelSize: Theme.smallFontSize
								}

								TextButton {
									id: retryNowBtn
									anchors.verticalCenter: parent.verticalCenter
									text: qsTr("Retry now")
									onClicked: if (root.session) root.session.retryNow()
								}
							}
						}

						Text {
							visible: !root.retrying && root.noteText !== ""
							width: parent.width
							textFormat: Text.PlainText
							wrapMode: Text.Wrap
							text: root.noteText
							color: Theme.textMuted
							font.pixelSize: Theme.smallFontSize
						}

						ProseText {
							id: reasoningProse
							visible: root.reasoningText !== ""
							width: parent.width
							streaming: root.shown && !root.retrying
							textFormat: TextEdit.MarkdownText
							markdownSource: root.reasoningText
							color: Theme.textMuted
							font.pixelSize: Theme.secondaryFontSize

							StreamCaret {
								visible: root.shown && !root.retrying && root.summaryText === "" && root.reasoningText !== ""
								anchorRect: reasoningProse.positionToRectangle(reasoningProse.length)
							}
						}

						ProseText {
							id: summaryProse
							visible: root.summaryText !== ""
							width: parent.width
							streaming: root.shown && !root.retrying
							textFormat: TextEdit.MarkdownText
							markdownSource: root.summaryText
							color: Theme.text
							font.pixelSize: Theme.secondaryFontSize

							StreamCaret {
								visible: root.shown && !root.retrying && root.summaryText !== ""
								anchorRect: summaryProse.positionToRectangle(summaryProse.length)
							}
						}

						Text {
							visible: !root.retrying && root.noteText === "" && root.reasoningText === "" && root.summaryText === ""
							width: parent.width
							textFormat: Text.PlainText
							text: qsTr("Waiting for summary\u2026")
							color: Theme.textMuted
							font.pixelSize: Theme.smallFontSize
						}
					}
				}
			}
		}
	}
}
