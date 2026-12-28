# Vendored md4c 0.5.2 with two local patches. Re-apply both when upgrading:
# - md_collect_marks: only "~~" marks strikethrough (a single "~" stays text).
# - MD_PARSER::ref_definition_line: share resolved reference definitions between split blocks.
#   Local ABI only: always zero-initialize MD_PARSER and rebuild all callers.
# Source: https://github.com/mity/md4c/archive/refs/tags/release-0.5.2.tar.gz
# Tarball SHA256: 55d0111d48fb11883aaee91465e642b8b640775a4d6993c2d0e7a8092758ef21

add_library(refgui_md4c STATIC
	md4c.c
	md4c.h
	entity.c
	entity.h
)

target_compile_definitions(refgui_md4c PUBLIC MD4C_USE_UTF8)
target_include_directories(refgui_md4c PUBLIC ${CMAKE_CURRENT_SOURCE_DIR})

set_target_properties(refgui_md4c PROPERTIES
	C_STANDARD 99
	C_STANDARD_REQUIRED ON
	AUTOMOC OFF
	AUTOUIC OFF
	AUTORCC OFF
)

if(MSVC)
	target_compile_options(refgui_md4c PRIVATE /W0)
else()
	target_compile_options(refgui_md4c PRIVATE -w)
endif()

if(REFGUI_SANITIZE AND NOT MSVC)
	target_compile_options(refgui_md4c PRIVATE -fsanitize=address,undefined -fno-omit-frame-pointer)
endif()
