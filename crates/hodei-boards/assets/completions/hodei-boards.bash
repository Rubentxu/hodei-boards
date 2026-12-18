#!/usr/bin/env bash
# Bash completion script for hodei-boards CLI
#
# Installation:
#   - Run: hodei-boards completion install --shell bash
#   - Or source directly in ~/.bashrc: source /path/to/hodei-boards.bash
#
# Requirements:
#   - Bash 3.2 or later
#   - bash-completion package (optional but recommended)

_hodei_boards() {
	local cur prev words cword
	if declare -F _init_completion >/dev/null 2>&1; then
		_init_completion || return
	else
		COMPREPLY=()
		cur="${COMP_WORDS[COMP_CWORD]}"
		prev="${COMP_WORDS[COMP_CWORD-1]}"
		words=("${COMP_WORDS[@]}")
		cword=$COMP_CWORD
	fi

	local line="${COMP_LINE}"
	local point="${COMP_POINT}"

	local completions
	completions=$(hodei-boards completion __complete "$line" "$point" 2>/dev/null)

	if [[ $? -ne 0 ]]; then
		return 0
	fi

	COMPREPLY=()
	local completion
	while IFS= read -r completion; do
		[[ -n "$completion" && "$completion" == "$cur"* ]] && COMPREPLY+=("$completion")
	done <<< "$completions"

	return 0
}

complete -F _hodei_boards hodei-boards
