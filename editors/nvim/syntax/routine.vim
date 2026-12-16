" Routine: colors that work without the language server.
if exists("b:current_syntax") | finish | endif

syn keyword routineKeyword mod import pub interface rn return type with uses mut as
syn keyword routineConditional if else match
syn keyword routineRepeat for in break continue
syn keyword routineConcurrency spawn first inbox restart
syn keyword routineException catch
syn keyword routineOperatorWord and or not
syn keyword routineBoolean true false none
syn keyword routineType i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 bool str void duration error map

syn match routineTypeName "\<[A-Z]\w*\>"
syn match routineFunction "\<\l\w*\ze("
syn match routineFunction "\(\<rn\s\+\)\@<=\w\+"
syn match routineModule "\<\(std\|io\|fs\|net\|proc\|env\|json\)\ze\."
syn match routineArrow "<-\|->"
syn match routineTry ")\@<=?"
syn match routineNumber "\<\d[0-9_]*\(\.\d\+\)\?\(ms\|s\|m\|h\)\?\>"
syn match routineNumber "\<0x[0-9a-fA-F_]\+\>\|\<0b[01_]\+\>"
syn match routineCharacter "'\(\\.\|[^'\\]\)'"

syn match routineEscape "\\." contained
syn match routineVar "\$\h\w*" contained
syn region routineInterp matchgroup=routineDelim start="\${" end="}" contained contains=TOP,routineComment,routineDoc
syn region routineString start=+"+ skip=+\\.+ end=+"+ oneline contains=routineEscape,routineVar,routineInterp

syn match routineComment "#.*$" contains=routineTodo,@Spell
syn match routineDoc "##.*$" contains=routineTodo,@Spell
syn keyword routineTodo TODO FIXME NOTE contained

hi def link routineKeyword Keyword
hi def link routineConditional Conditional
hi def link routineRepeat Repeat
hi def link routineConcurrency Statement
hi def link routineException Exception
hi def link routineOperatorWord Operator
hi def link routineBoolean Boolean
hi def link routineType Type
hi def link routineTypeName Type
hi def link routineFunction Function
hi def link routineModule Include
hi def link routineArrow Operator
hi def link routineTry Exception
hi def link routineNumber Number
hi def link routineCharacter Character
hi def link routineString String
hi def link routineEscape SpecialChar
hi def link routineVar Identifier
hi def link routineDelim Special
hi def link routineComment Comment
hi def link routineDoc SpecialComment
hi def link routineTodo Todo

let b:current_syntax = "routine"
