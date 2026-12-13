import QtQuick
import RefGui

// The "Output" of a tool call as text: live progress while running, danger-colored when
// the call failed, or a note when it finished without any.
ToolSection {
	id: section

	required property var call

	signal showAllRequested()

	readonly property bool hasLive: call.toolState === ToolState.running && call.liveOutput !== ""

	visible: section.hasLive || call.output !== "" || call.toolState === ToolState.done || call.toolState === ToolState.error
	label: qsTr("Output")

	OutputText {
		objectName: "toolOutputText"
		text: section.hasLive
			? section.call.liveOutput
			: (section.call.output !== "" ? section.call.output : qsTr("(no output)"))
		textColor: section.hasLive
			? Theme.textMuted
			: (section.call.failed || section.call.toolState === ToolState.error ? Theme.dangerText : Theme.textMuted)
		copyable: !section.hasLive && section.call.output !== ""
		showAll: section.call.showAll
		onShowAllRequested: section.showAllRequested()
	}
}
