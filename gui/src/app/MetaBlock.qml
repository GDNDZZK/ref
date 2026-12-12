import QtQuick
import RefGui

// The line under a message: for the user's, the time and the actions; for the reply, who
// wrote it, when, how many tokens it cost and the actions. Quiet until the pointer is over it.
Block {
	id: block

	required property string messageId
	required property string source
	required property real time
	required property real timeEnd
	required property string agent
	required property string modelId
	required property string variant
	required property real tokensIn
	required property real tokensOut
	required property bool interrupted
	required property bool errored
	required property bool human

	readonly property bool fromUser: source !== ""
	readonly property real restingOpacity: 0.6
	readonly property int rowHeight: Theme.metaLineHeight
	readonly property int itemSpacing: 8
	defaultBottomGap: Theme.metaAfterGap
	readonly property real replyTime: timeEnd > 0 ? timeEnd - time : 0
	readonly property real tokensPerSecond: replyTime > 0 ? tokensOut / (replyTime / Format.msPerSecond) : 0
	readonly property int maxPlausibleTokensPerSecond: 100000
	readonly property bool showsRate: tokensOut > 0 && tokensPerSecond > 0 && tokensPerSecond < maxPlausibleTokensPerSecond
	readonly property bool working: !fromUser && timeEnd === 0 && !errored && !interrupted
	readonly property color agentColor: Theme.agentColorByName(block.chat ? block.chat.agents : [], agent)
	readonly property string agentTitle: agent === "" ? "" : agent.charAt(0).toUpperCase() + agent.slice(1)

	Ticker {
		id: ticker
		interval: Format.msPerSecond
		running: block.working
	}
	CopiedFlag { id: copiedFlag }

	Item {
		id: row
		width: block.columnWidth
		height: block.rowHeight
		opacity: hover.hovered ? 1 : block.restingOpacity

		Behavior on opacity { NumberAnimation { duration: Motion.quick; easing.type: Motion.ease } }

		HoverHandler { id: hover }
		// User message facts, left: "○ You  HH:MM:SS" for human prompts, "HH:MM:SS" for shell/reminder.
		Row {
			visible: block.fromUser
			anchors.left: parent.left
			height: block.rowHeight
			spacing: block.itemSpacing

			Item {
				visible: block.human
				width: 8
				height: block.rowHeight

				Rectangle {
					anchors.centerIn: parent
					width: Theme.statusDotSize
					height: Theme.statusDotSize
					radius: width / 2
					color: "transparent"
					border.width: 1.5
					border.color: Theme.text
				}
			}
			MetaText {
				visible: block.human
				text: qsTr("You")
				color: Theme.text
				font.bold: true
			}
			MetaText {
				text: Format.clock(block.time)
				PlainToolTip { text: new Date(block.time).toLocaleString(); visible: userTimeHover.hovered }
				HoverHandler { id: userTimeHover }
			}
		}

		// The reply's facts, left. A fact that does not fit before the actions wraps below the line and is
		// cut off with all that follows it, so the facts never run under the actions.
		Flow {
			visible: !block.fromUser
			anchors.left: parent.left
			width: Math.max(0, row.width - actions.width - block.itemSpacing)
			height: block.rowHeight
			spacing: block.itemSpacing
			clip: true

			Item {
				width: 8
				height: block.rowHeight

				Rectangle {
					id: agentDot
					anchors.centerIn: parent
					width: Theme.statusDotSize
					height: Theme.statusDotSize
					radius: width / 2
					color: block.errored ? Theme.textMuted : block.agentColor

					Pulse { target: agentDot; running: block.working }
				}
			}
			MetaText {
				text: block.agentTitle
				color: agentDot.color
				font.bold: true
				visible: text !== ""
			}
			MetaText {
				text: block.modelId
				visible: block.modelId !== ""
			}
			MetaText {
				text: block.variant
				color: Theme.warningText
				visible: block.variant !== ""
			}
			MetaText {
				text: block.timeEnd > 0
					? Format.clock(block.time) + " \u2192 " + Format.clock(block.timeEnd) + " (" + Format.duration(block.replyTime) + ")"
					: Format.clock(block.time) + " \u00b7 " + Format.elapsed(ticker.now - block.time)
				PlainToolTip { text: new Date(block.time).toLocaleString(); visible: timeHover.hovered }
				HoverHandler { id: timeHover }
			}
			MetaText {
				text: "\u2191" + Format.tokens(block.tokensIn) + " \u2193" + Format.tokens(block.tokensOut)
				visible: block.tokensIn + block.tokensOut > 0
			}
			MetaText {
				text: Math.round(block.tokensPerSecond) + " tok/s"
				opacity: block.restingOpacity
				visible: block.showsRate
			}
			MetaText {
				text: qsTr("interrupted")
				color: Theme.warningText
				visible: block.interrupted
			}
		}

		// The actions, right.
		Row {
			id: actions
			anchors { right: parent.right; verticalCenter: parent.verticalCenter }
			spacing: block.itemSpacing
			MetaAction {
				visible: block.human
				iconName: "undo"
				label: qsTr("Undo")
				onTriggered: block.chat.undoRequested(block.messageId)
			}
			MetaAction {
				iconName: copiedFlag.copied ? "check" : "copy"
				label: qsTr("Copy")
				onTriggered: {
					block.chat.copyRequested(block.messageId)
					copiedFlag.flash()
				}
			}
		}
	}
}
