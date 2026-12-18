#!/usr/bin/env fish
# Fish completion script for hodei-boards CLI
#
# Installation:
#   - Copy to ~/.config/fish/completions/hodei-boards.fish
#   - Or use: hodei-boards completion install --shell fish
#
# Requirements:
#   - Fish 3.x or later

function __hodei_boards_complete
	set -l line (commandline -cp)
	set -l point (string length "$line")
	# Fish tracks cursor position differently than bash/zsh
	hodei-boards completion __complete "$line" "$point" 2>/dev/null
end

complete -c hodei-boards -f -a '(__hodei_boards_complete)'
