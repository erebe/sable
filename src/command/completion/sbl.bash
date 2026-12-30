# bash completion for sbl, installed by 'sbl completion bash'.
# Sandbox names come from 'sbl list --plain' and profile names from profile.d, read on each Tab.

# Print the sandboxes of the store selected on the command line, if any.
_sbl_sandboxes() {
    command "${COMP_WORDS[0]/#\~/$HOME}" "${_sbl_root[@]}" list --plain 2>/dev/null
}

_sbl_profiles() {
    local dir=${XDG_CONFIG_HOME:-$HOME/.config} file
    [[ $dir == /* ]] || dir=$HOME/.config
    for file in "$dir"/sable/profile.d/*.yaml; do
        [[ -f $file ]] || continue
        file=${file##*/}
        printf '%s\n' "${file%.yaml}"
    done
}

# Add each line of standard input that starts with the current word.
_sbl_add() {
    local line
    while IFS= read -r line; do
        [[ $line == "$cur"* ]] && COMPREPLY+=("$line")
    done
}

# Whether option $2 of subcommand $1 takes a value. An empty $1 is the implicit launch.
_sbl_takes_value() {
    case $2 in
        --sandbox-root | -u | --user) return 0 ;;
        -p | --profile) [[ -z $1 || $1 == launch || $1 == profile-check ]] ;;
        -f | --filter) [[ $1 == diff || $1 == merge ]] ;;
        -n | --lines) [[ $1 == logs ]] ;;
        *) return 1 ;;
    esac
}

# Complete the program and its arguments, starting at word $1, with the program's own completion.
_sbl_program() {
    if declare -F _comp_command_offset >/dev/null; then
        _comp_command_offset "$1"
    elif declare -F _command_offset >/dev/null; then
        _command_offset "$1"
    else
        compopt -o default
    fi
}

_sbl() {
    local cur=${COMP_WORDS[COMP_CWORD]} prev=${COMP_WORDS[COMP_CWORD - 1]}
    local cmd='' pos=0 value='' literal='' i word
    local -a _sbl_root=()
    COMPREPLY=()

    # '=' is a word break, so '--opt=value' reaches us as '--opt' '=' 'value'.
    if [[ $cur == = ]]; then
        cur=''
    elif [[ $prev == = ]]; then
        prev=${COMP_WORDS[COMP_CWORD - 2]}
    fi

    # Find the subcommand and how many of its positional arguments precede the cursor.
    for ((i = 1; i < COMP_CWORD; i++)); do
        word=${COMP_WORDS[i]}
        if [[ -n $value ]]; then
            [[ $word == = ]] && continue
            [[ $value == --sandbox-root ]] && _sbl_root=(--sandbox-root "${word/#\~/$HOME}")
            value=''
            continue
        fi
        if [[ -z $literal && $word == -* ]]; then
            if [[ $word == -- ]]; then
                literal=1
            elif _sbl_takes_value "$cmd" "$word"; then
                value=$word
            fi
            continue
        fi
        if [[ -z $cmd ]]; then
            case $word in
                launch | list | ls | layout | profile | diff | merge | remove | rm | delete | stop | logs | hyprland | hyperland | completion | help)
                    cmd=$word
                    continue
                    ;;
                *) cmd=launch ;; # 'sbl NAME' is short for 'sbl launch NAME'
            esac
        elif [[ $cmd == layout ]]; then
            # Name the layout command after its action, for example layout-view for 'layout view'.
            case $word in
                view | add) cmd=layout-$word ;;
                remove | rm | delete) cmd=layout-remove ;;
            esac
            continue
        elif [[ $cmd == profile ]]; then
            [[ $word == check || $word == llm ]] && cmd=profile-$word
            continue
        fi
        # Everything after the program belongs to it.
        if [[ $cmd == launch ]] && ((pos >= 1)); then
            _sbl_program "$i"
            return
        fi
        ((pos++))
    done

    if [[ -n $value ]]; then
        case $value in
            --sandbox-root | -f | --filter)
                compopt -o filenames
                mapfile -t COMPREPLY < <(compgen -d -- "$cur")
                ;;
            -u | --user)
                mapfile -t COMPREPLY < <(compgen -u -- "$cur")
                ;;
            -p | --profile)
                # A profile can also be a YAML file path.
                compopt -o filenames
                _sbl_add < <(_sbl_profiles; compgen -f -- "$cur")
                ;;
        esac
        return
    fi

    if [[ -z $literal && $cur == -* ]]; then
        local opts='--sandbox-root -u --user -h --help'
        case $cmd in
            '') opts+=' -p --profile -d --detach -V --version' ;;
            launch) opts+=' -p --profile -d --detach' ;;
            profile-check) opts+=' -p --profile --all' ;;
            list | ls | layout-view) opts+=' --plain' ;;
            diff) opts+=' -f --filter --plain' ;;
            merge) opts+=' -f --filter -F --force' ;;
            logs) opts+=' -f --follow -n --lines' ;;
            completion) opts+=' --print' ;;
        esac
        mapfile -t COMPREPLY < <(compgen -W "$opts" -- "$cur")
        return
    fi

    case $cmd in
        '')
            _sbl_add < <(_sbl_sandboxes)
            _sbl_add <<<$'launch\nlist\nls\nlayout\nprofile\ndiff\nmerge\nremove\nrm\ndelete\nstop\nlogs\nhyprland\ncompletion\nhelp'
            ;;
        launch)
            if ((pos == 0)); then
                _sbl_add < <(_sbl_sandboxes)
            else
                compopt -o filenames
                mapfile -t COMPREPLY < <(compgen -c -- "$cur")
            fi
            ;;
        layout)
            _sbl_add <<<$'view\nadd\nremove\nrm\ndelete'
            ;;
        profile)
            _sbl_add <<<$'check\nllm'
            ;;
        layout-add | layout-remove)
            case $cmd:$pos in
                *:0) _sbl_add < <(_sbl_sandboxes) ;;
                layout-add:1) _sbl_add <<<$'tmpfs\noverlay\nbind\nro-bind\nfile' ;;
                layout-add:2 | layout-add:3 | layout-remove:1)
                    compopt -o filenames
                    mapfile -t COMPREPLY < <(compgen -f -- "$cur")
                    ;;
            esac
            ;;
        layout-view | profile-check | diff | merge | remove | rm | delete | stop | logs)
            ((pos == 0)) && _sbl_add < <(_sbl_sandboxes)
            ;;
        completion)
            ((pos == 0)) && _sbl_add <<<$'bash\nfish'
            ;;
        help)
            ((pos == 0)) && _sbl_add <<<$'launch\nlist\nlayout\nprofile\ndiff\nmerge\nremove\nstop\nlogs\nhyprland\ncompletion'
            ;;
    esac
}

complete -F _sbl sbl
