pragma ComponentBehavior: Bound

import QtQuick
import RefGui

// Search results: for each file its path and the matching lines with their context.
ToolBodyBase {
	id: body

	readonly property var input: call.inputObject
	readonly property string pattern: Fields.stringOf(input, "pattern")
	readonly property string path: Fields.stringOf(input, "path")
	readonly property string glob: Fields.stringOf(input, "glob")
	readonly property bool literal: input.literal === true
	readonly property bool ignoreCase: input.ignore_case === true
	readonly property bool hasContext: Fields.hasNumber(input, "context") && input.context > 0
	readonly property int contextLines: hasContext ? Math.floor(input.context) : 0
	readonly property bool hasLimit: Fields.hasNumber(input, "limit") && Math.floor(input.limit) > 0
	readonly property int limitCount: hasLimit ? Math.floor(input.limit) : 0
	readonly property var filterItems: {
		const list = []
		if (path !== "")
			list.push({ key: qsTr("path"), value: path, objectName: "grepPathFilter" })
		if (glob !== "")
			list.push({ key: qsTr("files"), value: glob, objectName: "grepGlobFilter" })
		if (literal)
			list.push({ flag: true, label: qsTr("literal"), objectName: "grepLiteralFilter" })
		if (ignoreCase)
			list.push({ flag: true, label: qsTr("ignore case"), objectName: "grepIgnoreCaseFilter" })
		if (hasContext)
			list.push({ key: qsTr("context"), value: String(contextLines), objectName: "grepContextFilter" })
		if (hasLimit)
			list.push({ key: qsTr("limit"), value: String(limitCount), objectName: "grepLimitFilter" })
		return list
	}
	readonly property var groups: ToolInfo.listing(call.output)
	readonly property var meta: call.meta
	// The counts come with the finished result; a running call or one cut short has none.
	readonly property bool hasCounts: Fields.hasNumber(meta, "matches") && Fields.hasNumber(meta, "files")
	readonly property int matchCount: hasCounts ? meta.matches : 0 // only shown when hasCounts
	readonly property int fileCount: hasCounts ? meta.files : 0

	QueryBox {
		id: queryBox
		objectName: "grepQueryBox"
		width: body.contentWidth
		iconName: "search"
		pattern: body.pattern
		items: body.filterItems
	}

	Repeater {
		model: body.groups

		delegate: Column {
			id: group

			required property var modelData

			width: body.contentWidth
			spacing: 4

			Text {
				textFormat: Text.PlainText
				visible: group.modelData.path !== ""
				width: parent.width
				text: group.modelData.path
				elide: Text.ElideMiddle
				color: Theme.text
				font.family: Theme.monoFamily
				font.pixelSize: Theme.smallFontSize
				font.bold: true
			}
			LineView {
				width: parent.width
				rows: group.modelData.rows
				filePath: group.modelData.path
				highlightMode: LineViewDocument.Source
				showAll: body.call.showAll
				onShowAllRequested: body.showAllRequested()
			}
			Text {
				textFormat: Text.PlainText
				visible: group.modelData.notes.length > 0
				width: parent.width
				text: group.modelData.notes.join("\n")
				wrapMode: Text.Wrap
				color: Theme.textMuted
				font.pixelSize: Theme.smallFontSize
			}
		}
	}

	OutputText {
		visible: body.groups.length === 0 && !body.hasCounts && body.call.output !== ""
		width: body.contentWidth
		text: body.call.output
		textColor: body.call.failed || body.call.toolState === ToolState.error ? Theme.dangerText : Theme.textMuted
		showAll: body.call.showAll
		onShowAllRequested: body.showAllRequested()
	}

	Row {
		visible: body.hasCounts || body.meta.truncated === true
		spacing: 6

		ToolChip {
			visible: body.hasCounts
			text: qsTr("%n match(es) in %1", "", body.matchCount).arg(qsTr("%n file(s)", "", body.fileCount))
		}
		TruncatedChip {
			meta: body.meta
		}
	}
}
