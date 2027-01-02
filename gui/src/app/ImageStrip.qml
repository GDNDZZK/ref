pragma ComponentBehavior: Bound

import QtQuick
import RefGui

// The pictures of a message or tool call in a row, wrapping when the width runs out.
Flow {
	id: strip

	required property var images
	property string sessionId
	// A delegate can outlive the model switch. Its image IDs belong to the original session.
	property string ownerId
	Component.onCompleted: ownerId = sessionId

	signal imageClicked(var image)

	property int maxWidth: 160
	property int maxHeight: 96

	spacing: 8

	Repeater {
		model: strip.ownerId ? strip.images : null

		delegate: Thumbnail {
			required property var modelData

			sessionId: strip.ownerId
			image: modelData
			maxWidth: strip.maxWidth
			maxHeight: strip.maxHeight
			exportEnabled: strip.ownerId !== "" && strip.ownerId === strip.sessionId
			onClicked: {
				if (strip.ownerId === strip.sessionId)
					strip.imageClicked(modelData)
			}
		}
	}
}
