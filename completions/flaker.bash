_flaker() {
    local cur prev commands opts
    COMPREPLY=()
    cur="${COMP_WORDS[COMP_CWORD]}"
    prev="${COMP_WORDS[COMP_CWORD-1]}"
    commands="switch boot test build update diff gens rollback restore clean search option hosts doctor mcp git edit"
    opts="-f --flake -H --host --home -h --help -V --version --show-trace --impure --offline -L --print-build-logs"

    case "${prev}" in
        -f|--flake) COMPREPLY=( $(compgen -d -- "${cur}") ); return 0 ;;
        -H|--host|-i|--input|-r|--rev|-m|--message|-k|--keep|-K|--keep-since) return 0 ;;
    esac

    local command=""
    for word in "${COMP_WORDS[@]:1:COMP_CWORD-1}"; do
        if [[ " ${commands} " == *" ${word} "* ]]; then command="${word}"; break; fi
    done
    case "${command}" in
        switch|boot|test|build)
            opts="${opts} -u --update -i --input -r --rev -y --yes -m --message --commit -n --no-commit --push --no-push" ;;
        update) opts="${opts} -y --yes -m --message --commit -n --no-commit --push --no-push" ;;
        rollback) opts="${opts} --restore --no-restore -y --yes -m --message --commit -n --no-commit --push --no-push" ;;
        restore) opts="${opts} -y --yes -m --message --commit -n --no-commit --push --no-push" ;;
        search|option) opts="${opts} -o --options --local" ;;
        clean) opts="${opts} -k --keep -K --keep-since --gcroots --no-gcroots --optimise --no-home -n --dry-run -y --yes" ;;
        edit) COMPREPLY=( $(compgen -f -- "${cur}") ); return 0 ;;
        "") opts="${commands} ${opts}" ;;
    esac
    COMPREPLY=( $(compgen -W "${opts}" -- "${cur}") )
}
complete -F _flaker flaker
