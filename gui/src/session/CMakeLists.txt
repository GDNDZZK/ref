# Adapted from an early version of LightBlueCube/qutie
# The conversation as the QML front end shows it, kept in step with a session on the backend.
qt_add_library(refgui_session STATIC
	blocks.cpp
	blocks.h
	conversation_feed.cpp
	conversation_feed.h
	conversation_model.cpp
	conversation_model.h
	fence_splitter.cpp
	fence_splitter.h
	markdown_importer.cpp
	markdown_importer.h
	markdown_text.cpp
	markdown_text.h
	math_splitter.cpp
	math_splitter.h
	preview_image.h
	question_prompt.cpp
	question_prompt.h
	session_controller.cpp
	session_controller.h
	stream_commit.cpp
	stream_commit.h
	stream_pacer.cpp
	stream_pacer.h
	table_splitter.cpp
	table_splitter.h
	tool_content.cpp
	tool_content.h
)

target_include_directories(refgui_session PUBLIC ${PROJECT_SOURCE_DIR}/src)
target_link_libraries(refgui_session PUBLIC Qt6::Core Qt6::Gui refgui_proto refgui_client)
target_link_libraries(refgui_session PRIVATE refgui_md4c)
refgui_configure_target(refgui_session)
