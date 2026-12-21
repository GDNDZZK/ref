pragma Singleton
import QtQuick

// The ids of the commands QML runs by name; the registry is in workspace_commands.cpp.
QtObject {
	readonly property string sidebar: "sidebar"
	readonly property string newSession: "new"
	readonly property string newSessionIn: "new-in"
	readonly property string watch: "watch"
	readonly property string detach: "detach"
	readonly property string mcp: "mcp"
	readonly property string settings: "settings"
	readonly property string config: "config"
	readonly property string reload: "reload"
	readonly property string agents: "agents"
	readonly property string models: "models"
	readonly property string palette: "palette"
	readonly property string uiZoomIn: "ui-zoom-in"
	readonly property string uiZoomOut: "ui-zoom-out"
	readonly property string uiZoomReset: "ui-zoom-reset"
	readonly property string floating: "floating"
	readonly property string stash: "stash"
	readonly property string stashed: "stashed"
	readonly property string backend: "backend"
	readonly property string update: "update"
	readonly property string goal: "goal"
}
