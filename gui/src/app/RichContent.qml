pragma ComponentBehavior: Bound

import QtQuick
import RefGui

// Unified rich text renderer: dispatches parsed segments ("markdown", "code", "math", "table")
// to ProseText, CodeCard, MathCard, and TableCard without depending on ListView/Block.
Column {
	id: root

	property var segments: []
	property real contentWidth: 0
	property color textColor: Theme.text
	property int fontSize: Theme.fontSize
	property bool streaming: false

	signal imageClicked(var image)

	width: contentWidth
	spacing: Theme.blockSpacing

	Repeater {
		model: root.segments ?? []

		delegate: Item {
			id: segment

			required property var modelData

			width: root.contentWidth
			height: segmentLoader.item ? (segmentLoader.item as Item).height : 0

			Loader {
				id: segmentLoader

				width: parent.width
				sourceComponent: {
					switch (segment.modelData.kind) {
					case "code":
						return codeComponent
					case "math":
						return mathComponent
					case "table":
						return tableComponent
					default:
						return markdownComponent
					}
				}
			}

			Component {
				id: markdownComponent

				ProseText {
					width: segmentLoader.width
					textFormat: TextEdit.MarkdownText
					text: segment.modelData.content ?? ""
					rawMarkdown: segment.modelData.rawContent ?? ""
					color: root.textColor
					font.pixelSize: root.fontSize
					streaming: root.streaming
				}
			}

			Component {
				id: codeComponent

				CodeCard {
					width: segmentLoader.width
					content: segment.modelData.content ?? ""
					language: segment.modelData.language ?? ""
					streaming: root.streaming
					onImageClicked: image => root.imageClicked(image)
				}
			}

			Component {
				id: mathComponent

				MathCard {
					width: segmentLoader.width
					content: segment.modelData.content ?? ""
					streaming: root.streaming
				}
			}

			Component {
				id: tableComponent

				TableCard {
					width: segmentLoader.width
					content: segment.modelData.content ?? ""
					tableHeaders: segment.modelData.tableHeaders ?? []
					tableAlignments: segment.modelData.tableAlignments ?? []
					tableRows: segment.modelData.tableRows ?? []
					rawTableHeaders: segment.modelData.rawTableHeaders ?? []
					rawTableRows: segment.modelData.rawTableRows ?? []
					streaming: root.streaming
				}
			}
		}
	}
}
