import QtQuick
import RefGui

// A call that talks to another session: who it concerns, what was said, and the answer.
ToolBodyBase {
	id: body

	readonly property var input: call.inputObject
	readonly property var targetInfo: SessionTools.extractTarget(call.toolName, input, call.output, call.meta)
	readonly property string rawWho: ToolInfo.firstText(input, ["to", "name", "session"]) || targetInfo.sessionName || targetInfo.sessionId
	readonly property string rawTarget: targetInfo.sessionId !== "" ? targetInfo.sessionId : targetInfo.sessionQuery
	readonly property string targetSessionId: call.chat ? call.chat.resolveSessionId(rawTarget) : ""
	readonly property string who: call.chat ? call.chat.resolveSessionLabel(rawTarget, rawWho) : rawWho
	readonly property bool hasTargetLink: targetSessionId !== ""
	readonly property var targetHint: targetInfo.messageId !== ""
		? ({ messageId: targetInfo.messageId })
		: (targetInfo.fallbackFirstMessage ? ({ seq: 0 }) : ({}))
	readonly property string said: ToolInfo.firstText(input, ["message", "prompt"])
	readonly property bool isGoalCapableTool: call.toolName === "create_session" || call.toolName === "resume_session"
	readonly property string goalText: isGoalCapableTool ? ToolInfo.firstText(input, ["goal_text"]).trim() : ""
	readonly property var goalFiles: {
		if (!isGoalCapableTool || !input || !Array.isArray(input.goal_files))
			return []
		const out = []
		for (let i = 0; i < input.goal_files.length; ++i) {
			const entry = input.goal_files[i]
			if (typeof entry === "string") {
				const trimmed = entry.trim()
				if (trimmed !== "")
					out.push(trimmed)
			}
		}
		return out
	}
	readonly property bool hasGoalSection: goalText !== "" || goalFiles.length > 0
	readonly property var richSegments: call.richBlocks ?? []
	readonly property bool hasRichSegments: richSegments.length > 0
	readonly property int barWidth: 3
	readonly property int barGap: 10

	function ensureTargetLookup() {
		if (rawTarget !== "" && !hasTargetLink && call && call.chat && typeof call.chat.requestSessionLookup === "function")
			call.chat.requestSessionLookup(rawTarget)
	}

	Component.onCompleted: ensureTargetLookup()
	onRawTargetChanged: ensureTargetLookup()
	Connections {
		target: body.call ? body.call.chat : null
		function onKnownSessionsChanged() {
			body.ensureTargetLookup()
		}
	}

	Row {
		id: targetRow
		visible: body.who !== ""
		spacing: 8

		Icon {
			id: targetIcon
			anchors.verticalCenter: parent.verticalCenter
			name: SessionTools.iconOf(body.call.toolName)
			color: Theme.infoText
		}
		Item {
			id: targetLink
			objectName: "sessionToolTargetLink"
			property bool tipWanted: false
			anchors.verticalCenter: parent.verticalCenter
			width: Math.min(targetLabel.implicitWidth, Math.max(0, body.contentWidth - targetIcon.width - targetRow.spacing))
			height: targetLabel.implicitHeight
			Accessible.role: body.hasTargetLink ? Accessible.Button : Accessible.StaticText
			Accessible.name: body.who
			Accessible.description: body.hasTargetLink ? qsTr("Jump to session") : ""

			Text {
				id: targetLabel
				textFormat: Text.PlainText
				width: parent.width
				elide: Text.ElideRight
				text: body.who
				color: Theme.infoText
				font.pixelSize: Theme.codeFontSize
				font.bold: true
				font.underline: body.hasTargetLink && targetHover.hovered
			}
			HoverHandler {
				id: targetHover
				enabled: body.hasTargetLink
				cursorShape: body.hasTargetLink ? Qt.PointingHandCursor : Qt.ArrowCursor
				onHoveredChanged: {
					if (hovered && body.hasTargetLink)
						targetLink.tipWanted = true
				}
			}
			TapHandler {
				enabled: body.hasTargetLink
				onTapped: {
					if (body.call.chat && body.targetSessionId !== "")
						body.call.chat.sessionRequested(body.targetSessionId, body.targetHint)
				}
			}
			Loader {
				active: body.hasTargetLink && targetLink.tipWanted
				sourceComponent: PlainToolTip {
					parent: targetLink
					visible: body.hasTargetLink && targetHover.hovered
					text: qsTr("Jump to session")
				}
			}
		}
	}

	Rectangle {
		id: goalSection
		objectName: "sessionToolGoalSection"
		visible: body.hasGoalSection
		width: body.contentWidth
		height: body.hasGoalSection ? goalSectionColumn.implicitHeight + 16 : 0
		radius: Theme.radiusSmall
		color: Theme.surface
		border.color: Theme.border

		Column {
			id: goalSectionColumn
			x: 10
			y: 8
			width: Math.max(0, goalSection.width - 20)
			spacing: 6

			Row {
				id: goalHeaderRow
				spacing: 6
				width: goalSectionColumn.width

				Icon {
					anchors.verticalCenter: parent.verticalCenter
					name: "todo"
					size: 16
					color: Theme.textMuted
				}
				Text {
					textFormat: Text.PlainText
					anchors.verticalCenter: parent.verticalCenter
					text: qsTr("Goal")
					color: Theme.textMuted
					font.pixelSize: Theme.smallFontSize
					font.bold: true
				}
			}

			ProseText {
				id: goalBodyText
				objectName: "sessionToolGoalText"
				visible: body.goalText !== ""
				width: goalSectionColumn.width
				text: body.goalText
				textFormat: TextEdit.PlainText
				color: Theme.text
				font.pixelSize: Theme.codeFontSize
			}

			Flow {
				id: goalFilesFlow
				objectName: "sessionToolGoalFiles"
				visible: body.goalFiles.length > 0
				width: goalSectionColumn.width
				spacing: 6

				Repeater {
					model: body.goalFiles

					delegate: Rectangle {
						id: goalFileChip
						objectName: "sessionToolGoalFileChip"
						required property string modelData
						readonly property real maxChipWidth: Math.max(0, goalFilesFlow.width)
						width: Math.min(goalFileChipRow.implicitWidth + 14, maxChipWidth)
						height: 24
						radius: Theme.radiusSmall
						color: Theme.codeBackground
						border.color: Theme.border

						Row {
							id: goalFileChipRow
							anchors.centerIn: parent
							spacing: 4

							Icon {
								id: goalFileIcon
								anchors.verticalCenter: parent.verticalCenter
								name: "file-text"
								size: 16
								color: Theme.textMuted
							}
							Text {
								textFormat: Text.PlainText
								anchors.verticalCenter: parent.verticalCenter
								width: Math.min(implicitWidth, Math.max(0, goalFileChip.maxChipWidth - 14 - goalFileIcon.width - goalFileChipRow.spacing))
								text: goalFileChip.modelData
								color: Theme.textMuted
								font.family: Theme.monoFamily
								font.pixelSize: Theme.smallFontSize
								elide: Text.ElideMiddle
							}
						}

						HoverHandler { id: goalFileHover }
						PlainToolTip {
							visible: goalFileHover.hovered
							text: goalFileChip.modelData
						}
					}
				}
			}
		}
	}

	Item {
		visible: body.said !== "" || body.hasRichSegments
		width: body.contentWidth
		height: body.hasRichSegments ? richSaid.height : plainSaid.height

		Rectangle {
			width: body.barWidth
			height: parent.height
			radius: width / 2
			color: Theme.info
		}
		RichContent {
			id: richSaid
			visible: body.hasRichSegments
			x: body.barWidth + body.barGap
			contentWidth: parent.width - x
			segments: body.richSegments
			onImageClicked: image => {
				if (body.call.chat)
					body.call.chat.imageClicked(image)
			}
		}
		ProseText {
			id: plainSaid
			visible: !body.hasRichSegments
			x: body.barWidth + body.barGap
			width: parent.width - x
			text: body.said
			textFormat: TextEdit.PlainText
			font.pixelSize: Theme.codeFontSize
		}
	}

	OutputSection {
		call: body.call
		width: body.contentWidth
		onShowAllRequested: body.showAllRequested()
	}
}
