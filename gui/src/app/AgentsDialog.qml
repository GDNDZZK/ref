pragma ComponentBehavior: Bound
import QtQuick
import RefGui

// Picks the agent of one session.
SessionDialog {
	id: dialog

	readonly property var builtinDescriptions: ({
		build: {
			defaults: ["Default agent with full tool access."],
			text: qsTr("Default agent with full tool access.")
		},
		plan: {
			defaults: ["Analysis and planning; can only create or edit Markdown (.md) files."],
			text: qsTr("Analysis and planning; can only create or edit Markdown (.md) files.")
		},
		general: {
			defaults: ["General-purpose agent for multi-step tasks; runs in its own session."],
			text: qsTr("General-purpose agent for multi-step tasks; runs in its own session.")
		},
		explore: {
			defaults: ["Fast read-only agent for finding files, searching code, and answering codebase questions."],
			text: qsTr("Fast read-only agent for finding files, searching code, and answering codebase questions.")
		},
		ref: {
			defaults: [
				"Configures and updates ref itself: manages ref.json, profiles.json & remote subscriptions, skills, MCP servers, providers, permissions, delays, custom agents, commands, release notes, and self-updates.",
				"Configures and updates ref itself: manages ref.json, skills, MCP servers, providers, permissions, delays, custom agents, commands, release notes, and self-updates."
			],
			text: qsTr("Configures and updates ref itself: manages ref.json, profiles.json & remote subscriptions, skills, MCP servers, providers, permissions, delays, custom agents, commands, release notes, and self-updates.")
		},
		compaction: {
			defaults: ["Summarizes the conversation when the context is compacted (/compact, automatic)."],
			text: qsTr("Summarizes the conversation when the context is compacted (/compact, automatic).")
		}
	})

	function displayDescription(agent) {
		const raw = agent.description ?? ""
		const entry = Object.prototype.hasOwnProperty.call(dialog.builtinDescriptions, agent.name)
			? dialog.builtinDescriptions[agent.name]
			: undefined
		return entry && entry.defaults.includes(raw.trim()) ? entry.text : raw
	}

	readonly property string needle: list.text.trim().toLowerCase()
	readonly property var shown: {
		const agents = Workspace.config.agents.map((agent, index) => Object.assign({position: index}, agent))
		return agents.filter(agent => {
			if (needle === "")
				return true
			const shownDescription = dialog.displayDescription(agent)
			const haystack = shownDescription === agent.description
				? agent.name + " " + shownDescription
				: agent.name + " " + shownDescription + " " + agent.description
			return haystack.toLowerCase().includes(needle)
		})
	}

	title: qsTr("Switch agent")
	onAccepted: list.activateCurrent()

	PickList {
		id: list
		width: parent.width
		placeholderText: qsTr("Search agents")
		emptyText: Workspace.config.agents.length === 0 ? qsTr("No agents configured") : qsTr("Nothing found")
		emptyActionText: Workspace.config.agents.length === 0 ? qsTr("Open configuration…") : ""
		onEmptyActionTriggered: Workspace.openDialog(DialogId.config)
		initialIndex: dialog.shown.findIndex(agent => agent.name === dialog.session.agent)
		model: dialog.shown
		delegate: PickRow {
			id: row
			required property var modelData
			selected: modelData.name === dialog.session.agent
			onActivated: {
				Workspace.setAgent(dialog.sessionId, modelData.name)
				dialog.close()
			}

			Rectangle {
				x: Theme.dialogPadding
				anchors.verticalCenter: parent.verticalCenter
				width: Theme.statusDotSize
				height: Theme.statusDotSize
				radius: width / 2
				color: Theme.agentColor(row.modelData.color, row.modelData.position)
			}
			Column {
				anchors { left: parent.left; leftMargin: Theme.dialogPadding + 20; right: row.check.left; rightMargin: 12; verticalCenter: parent.verticalCenter }
				spacing: 2

				Text {
					textFormat: Text.PlainText
					width: parent.width
					text: row.modelData.name
					color: Theme.text
					font.pixelSize: Theme.fontSize
					elide: Text.ElideRight
				}
				Text {
					textFormat: Text.PlainText
					width: parent.width
					text: dialog.displayDescription(row.modelData)
					color: Theme.textMuted
					font.pixelSize: Theme.smallFontSize
					elide: Text.ElideRight
				}
			}
		}
	}
}
