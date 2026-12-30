function fe --wraps=fe --description 'File explorer; quitting with q leaves you in the last folder'
    set -l tmp (mktemp); or return
    command fe --cd-file $tmp $argv
    set -l code $status
    set -l dir (command cat -- $tmp | string collect)
    command rm -f -- $tmp
    if test -n "$dir"; and test -d "$dir"
        cd -- $dir
    end
    return $code
end
