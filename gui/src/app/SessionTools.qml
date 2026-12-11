pragma Singleton
import QtQuick

// The tools that talk to other sessions, with the icon each shows (see SessionBody and ToolBody).
QtObject {
	readonly property var icons: ({
		"send_message": "chat-send",
		"create_session": "chat-plus",
		"resume_session": "chat-plus",
		"list_sessions": "chat-list",
		"message_status": "chat-send",
		"close_session": "chat-x",
		"read_session": "chat"
	})

	function isSessionTool(toolName) {
		return Fields.has(icons, toolName)
	}

	// The icon of a session tool; the chat icon for any other name.
	function iconOf(toolName) {
		return isSessionTool(toolName) ? icons[toolName] : "chat"
	}
	function extractTarget(toolName, inputObject, output, meta) {
		const input = inputObject ?? ({})
		const out = typeof output === "string" ? output : ""
		const metaObj = meta ?? ({})

		let sessionId = Fields.stringOf(metaObj, "session_id").trim()
		let messageId = Fields.stringOf(metaObj, "message_id").trim()
		let sessionName = ""

		if (toolName === "message_status" && out !== "") {
			const statusMatch = out.match(/\bMessage\s+[^\s"]+\s+to\s+"([^"]+)"/)
			if (statusMatch && statusMatch[1])
				sessionName = statusMatch[1].trim()
		}

		if (sessionId === "" && out !== "") {
			const patterns = [
				/Delivered to "[^"]*" \((ses_[^)\s]+)\)/,
				/Created session "[^"]*" \(id (ses_[^)\s]+)\)/,
				/Resumed session "[^"]*" \(id (ses_[^)\s]+)\)/,
				/Session "[^"]*" \(id (ses_[^)\s]+)\)/,
				/Closed session "[^"]*" \((ses_[^)\s]+)\)/
			]
			for (let i = 0; i < patterns.length; ++i) {
				const m = out.match(patterns[i])
				if (m && m[1]) {
					sessionId = m[1].trim()
					break
				}
			}
		}

		if (messageId === "" && out !== "") {
			const msgMatch = out.match(/\b[Mm]essage id ([A-Za-z0-9_-]+)/)
			if (msgMatch && msgMatch[1])
				messageId = msgMatch[1].trim()
		}

		let sessionQuery = ""
		if (toolName !== "create_session") {
			const queryKeys = ["to", "name", "session"]
			for (let i = 0; i < queryKeys.length; ++i) {
				const v = Fields.stringOf(input, queryKeys[i]).trim()
				if (v !== "") {
					sessionQuery = v
					break
				}
			}
			if (sessionQuery === "" && toolName === "message_status")
				sessionQuery = sessionName
		}

		if (messageId === "")
			messageId = Fields.stringOf(input, "message_id").trim()

		return {
			sessionId: sessionId,
			sessionName: sessionName,
			sessionQuery: sessionQuery,
			messageId: messageId,
			fallbackFirstMessage: toolName === "create_session" && messageId === ""
		}
	}
}
