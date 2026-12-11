pragma ComponentBehavior: Bound

import QtQuick
import RefGui

// Found paths, one to a row; folders end with a slash.
ToolBodyBase {
	id: body

	readonly property var input: call.inputObject
	readonly property string pattern: Fields.stringOf(input, "pattern")
	readonly property string path: Fields.stringOf(input, "path")
	readonly property string entryType: Fields.stringOf(input, "type").trim().toLowerCase()
	readonly property bool hasLimit: Fields.hasNumber(input, "limit") && Math.floor(input.limit) > 0
	readonly property int limitCount: hasLimit ? Math.floor(input.limit) : 0
	readonly property string entryTypeLabel: {
		if (entryType === "file")
			return qsTr("files only")
		if (entryType === "dir")
			return qsTr("dirs only")
		if (entryType === "any")
			return qsTr("any")
		return entryType
	}
	readonly property var filterItems: {
		const list = []
		if (path !== "")
			list.push({ key: qsTr("path"), value: path, objectName: "findPathFilter" })
		if (entryType !== "")
			list.push({ key: qsTr("type"), value: entryTypeLabel, objectName: "findTypeFilter" })
		if (hasLimit)
			list.push({ key: qsTr("limit"), value: String(limitCount), objectName: "findLimitFilter" })
		return list
	}
	readonly property var meta: call.meta
	readonly property int rowHeight: 24
	// The count comes with the finished result; a running call has none.
	readonly property bool hasCount: Fields.hasNumber(meta, "count")
	readonly property int resultCount: hasCount ? meta.count : 0 // only shown when hasCount
	readonly property bool errored: call.failed || call.toolState === ToolState.error
	readonly property bool noMatches: (hasCount && resultCount === 0) || call.output.startsWith("No files found")
	readonly property string truncationNoticePrefix: "[Showing " // starts the backend's note that the list was cut
	readonly property var paths: (errored || noMatches)
		? []
		: call.output.split("\n").filter(line => line !== "" && !line.startsWith(truncationNoticePrefix))

	QueryBox {
		id: queryBox
		objectName: "findQueryBox"
		width: body.contentWidth
		iconName: "folder-search"
		pattern: body.pattern
		items: body.filterItems
	}

	Column {
		objectName: "findPathsColumn"
		visible: body.paths.length > 0
		width: body.contentWidth

		Repeater {
			objectName: "findPathsRepeater"
			model: body.paths

			delegate: Row {
				id: entry

				required property string modelData
				readonly property var parts: ToolInfo.splitPath(modelData)

				height: body.rowHeight
				spacing: 8

				Icon {
					anchors.verticalCenter: parent.verticalCenter
					name: entry.parts.isDirectory ? "folder" : "file"
					color: Theme.textMuted
				}
				Row {
					anchors.verticalCenter: parent.verticalCenter

					Text {
						textFormat: Text.PlainText
						text: entry.parts.directory
						color: Theme.textMuted
						font.family: Theme.monoFamily
						font.pixelSize: Theme.smallFontSize
					}
					Text {
						textFormat: Text.PlainText
						text: entry.parts.name + (entry.parts.isDirectory ? "/" : "")
						color: Theme.text
						font.family: Theme.monoFamily
						font.pixelSize: Theme.smallFontSize
					}
				}
			}
		}
	}

	OutputText {
		objectName: "findOutputText"
		visible: body.paths.length === 0 && body.call.output !== ""
		width: body.contentWidth
		text: body.call.output
		textColor: body.errored ? Theme.dangerText : Theme.textMuted
		showAll: body.call.showAll
		onShowAllRequested: body.showAllRequested()
	}

	Row {
		visible: body.hasCount || body.meta.truncated === true
		spacing: 6

		ToolChip {
			visible: body.hasCount
			text: qsTr("%n result(s)", "", body.resultCount)
		}
		TruncatedChip {
			meta: body.meta
		}
	}
}
