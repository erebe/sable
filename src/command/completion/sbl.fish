# fish completion for sbl, installed by 'sbl completion fish'.
# Sandbox names come from 'sbl list --plain' and profile names from profile.d, read on each Tab.

# Print three lines describing the words before the cursor: the subcommand
# ('-' before one, 'launch' for 'sbl NAME', 'layout-view' for 'sbl layout view',
# 'profile-check' for 'sbl profile check'),
# how many of its positional
# arguments are complete, and the index of the launched program (0 if none yet).
function __sbl_state
    set -l tokens (commandline -opc)
    set -l cmd -
    set -l pos 0
    set -l value 0
    set -l literal 0
    for i in (seq 2 (count $tokens))
        set -l word $tokens[$i]
        if test $value = 1
            set value 0
            continue
        end
        if test $literal = 0; and string match -q -- '-*' $word
            if test $word = --
                set literal 1
            else if __sbl_takes_value $cmd $word
                set value 1
            end
            continue
        end
        if test $cmd = -
            if contains -- $word launch list ls layout profile diff merge remove rm delete stop logs hyprland hyperland completion help
                set cmd $word
                continue
            end
            # 'sbl NAME' is short for 'sbl launch NAME'.
            set cmd launch
        else if test $cmd = layout
            switch $word
                case view
                    set cmd layout-view
                case add
                    set cmd layout-$word
                case remove rm delete
                    set cmd layout-remove
            end
            continue
        else if test $cmd = profile
            switch $word
                case check llm
                    set cmd profile-$word
            end
            continue
        end
        # Everything after the program belongs to it.
        if test $cmd = launch; and test $pos -ge 1
            printf '%s\n' launch $pos $i
            return
        end
        set pos (math $pos + 1)
    end
    printf '%s\n' $cmd $pos 0
end

function __sbl_takes_value --argument-names cmd option
    switch $option
        case --sandbox-root -u --user
            return 0
        case -p --profile
            contains -- $cmd - launch profile-check
        case -f --filter
            contains -- $cmd diff merge
        case -n --lines
            test $cmd = logs
        case '*'
            return 1
    end
end

# True when the cursor is at positional argument POS of one of the given subcommands.
function __sbl_at --argument-names pos
    set -l state (__sbl_state)
    test $state[3] = 0; and test $state[2] = $pos; and contains -- $state[1] $argv[2..]
end

# True when the cursor is before the program, so sbl options still apply.
function __sbl_cmd
    set -l state (__sbl_state)
    test $state[3] = 0; and contains -- $state[1] $argv
end

function __sbl_in_program
    set -l state (__sbl_state)
    test $state[3] != 0
end

# Complete the program's arguments with the program's own completion.
function __sbl_complete_program
    set -l start (__sbl_state)[3]
    test $start != 0; or return
    set -l tokens (commandline -opc)
    complete -C (string join -- ' ' (string escape -- $tokens[$start..]) (commandline -ct))
end

# List the sandboxes of the store selected on the command line, if any.
function __sbl_sandboxes
    set -l tokens (commandline -opc)
    set -l root
    if set -l i (contains -i -- --sandbox-root $tokens)
        set root --sandbox-root $tokens[(math $i + 1)]
    else if set -l value (string replace -rf -- '^--sandbox-root=' '' $tokens)
        set root --sandbox-root $value[-1]
    end
    set -l sbl (string replace -r -- '^~' $HOME $tokens[1])
    set root (string replace -r -- '^~' $HOME $root)
    command $sbl $root list --plain 2>/dev/null
end

function __sbl_profiles
    set -l dir $XDG_CONFIG_HOME
    string match -q -- '/*' "$dir"; or set dir $HOME/.config
    for file in $dir/sable/profile.d/*.yaml
        test -f $file; and string replace -r -- '^.*/(.*)\.yaml$' '$1' $file
    end
end

complete -c sbl -f

# Options of every subcommand
complete -c sbl -n 'not __sbl_in_program' -l sandbox-root -x -a '(__fish_complete_directories)' -d 'Private directory for named sandboxes'
complete -c sbl -n 'not __sbl_in_program' -s u -l user -x -a '(__fish_complete_users)' -d 'As root, use the home and profiles of this user'
complete -c sbl -n 'not __sbl_in_program' -s h -l help -d 'Print help'
complete -c sbl -n '__sbl_at 0 -' -s V -l version -d 'Print version'

# Subcommands, and sandbox names for 'sbl NAME'
complete -c sbl -n '__sbl_at 0 -' -a launch -d 'Run a program in a sandbox (default)'
complete -c sbl -n '__sbl_at 0 -' -a 'list ls' -d 'List, start, stop, restart or delete sandboxes'
complete -c sbl -n '__sbl_at 0 -' -a layout -d 'Browse saved mounts or change explicit mounts'
complete -c sbl -n '__sbl_at 0 -' -a profile -d 'Show what a launch profile resolves to'
complete -c sbl -n '__sbl_at 0 -' -a diff -d 'Show changes in a sandbox'
complete -c sbl -n '__sbl_at 0 -' -a merge -d 'Apply a sandbox\'s changes to the host'
complete -c sbl -n '__sbl_at 0 -' -a 'remove rm delete' -d 'Delete a sandbox and its changes'
complete -c sbl -n '__sbl_at 0 -' -a stop -d 'Stop a foreground or detached sandbox'
complete -c sbl -n '__sbl_at 0 -' -a logs -d 'Read the user journal by sandbox name'
complete -c sbl -n '__sbl_at 0 -' -a hyprland -d 'Move sandbox windows to their own Hyprland workspace'
complete -c sbl -n '__sbl_at 0 -' -a completion -d 'Install shell completion'
complete -c sbl -n '__sbl_at 0 -' -a help -d 'Print help for a subcommand'
complete -c sbl -n '__sbl_at 0 - launch layout-view layout-add layout-remove profile-check diff merge remove rm delete stop logs' -a '(__sbl_sandboxes)' -d Sandbox
complete -c sbl -n '__sbl_at 0 help' -a 'launch list layout profile diff merge remove stop logs hyprland completion'

# list
complete -c sbl -n '__sbl_cmd list ls' -l plain -d 'Print names instead of opening the table'

# layout
complete -c sbl -n '__sbl_at 0 layout' -a view -d 'Browse and edit saved mounts'
complete -c sbl -n '__sbl_cmd layout-view' -l plain -d 'Print a table instead of opening the tree'
complete -c sbl -n '__sbl_at 0 layout' -a add -d 'Append a mount'
complete -c sbl -n '__sbl_at 0 layout' -a 'remove rm delete' -d 'Remove a mount'
complete -c sbl -n '__sbl_at 1 layout-add' -a 'tmpfs overlay bind ro-bind file' -d 'Mount type'
complete -c sbl -n '__sbl_at 2 layout-add; or __sbl_at 3 layout-add; or __sbl_at 1 layout-remove' -F

# profile
complete -c sbl -n '__sbl_at 0 profile' -a check -d 'Show the profile a new sandbox would get'
complete -c sbl -n '__sbl_at 0 profile' -a llm -d 'Print a guide for an LLM writing profiles'
complete -c sbl -n '__sbl_cmd profile-check' -s p -l profile -r -F -a '(__sbl_profiles)' -d 'Profile name or YAML file'
complete -c sbl -n '__sbl_cmd profile-check' -l all -d 'Check every profile and partial'

# launch
complete -c sbl -n '__sbl_cmd - launch' -s p -l profile -r -F -a '(__sbl_profiles)' -d 'Profile name or YAML file'
complete -c sbl -n '__sbl_cmd - launch' -s d -l detach -d 'Run in the background with output in the journal'
complete -c sbl -n '__sbl_at 1 launch' -a '(__fish_complete_command)'
complete -c sbl -n __sbl_in_program -a '(__sbl_complete_program)'

# diff and merge
complete -c sbl -n '__sbl_cmd diff merge' -s f -l filter -x -a '(__fish_complete_directories)' -d 'Only this absolute path'
complete -c sbl -n '__sbl_cmd diff' -l plain -d 'Print changes instead of opening the tree'
complete -c sbl -n '__sbl_cmd merge' -s F -l force -d 'Allow overwriting newer host files'

# logs
complete -c sbl -n '__sbl_cmd logs' -s f -l follow -d 'Keep printing new output'
complete -c sbl -n '__sbl_cmd logs' -s n -l lines -x -d 'Show only the most recent lines'

# completion
complete -c sbl -n '__sbl_at 0 completion' -a 'bash fish'
complete -c sbl -n '__sbl_cmd completion' -l print -d 'Write the script to standard output'
