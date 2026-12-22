#!/bin/sh
# Deck が作業の会話の PATH の先頭に置く gh（#306、docs/gh-identity.md）。GitHub に書く前に、gh の今の
# 名義が DECK_GH_LOGIN と同じかを確かめ、違うか読めなければ本物の gh を呼ばずに終わる。
# Deck が起動のたびに置き直すので、ここを直しても残らない。
set -u
set -f

mark=.deck-gh-gate
blocked=@BLOCKED@
expected=${DECK_GH_LOGIN-}

# 本物の gh。関門のフォルダ（ほかの Deck が置いたものも）は印で見分けて飛ばす。
real=
IFS=:
for dir in $PATH; do
  case $dir in
    /*) ;;
    *) continue ;;
  esac
  [ -e "$dir/$mark" ] && continue
  if [ -f "$dir/gh" ] && [ -x "$dir/gh" ]; then
    real=$dir/gh
    break
  fi
done
unset IFS
if [ -z "$real" ]; then
  echo "Deck の関門: 本物の gh が PATH にない" >&2
  exit 127
fi

# 名義を確かめる相手のホスト（gh api の --hostname）と、gh api のメソッド。
host=
method=

# gh api が読むだけか。知らない旗や読み切れない形は、書き込みとして扱う。
api_reads() {
  endpoint= params= query= write=
  while [ $# -gt 0 ]; do
    arg=$1
    shift
    given=
    case $arg in
      --)
        [ $# -gt 0 ] && endpoint=$1
        break
        ;;
      --*=*)
        flag=${arg%%=*}
        value=${arg#*=}
        given=1
        ;;
      -[XfFHpqt]?*)
        value=${arg#-?}
        flag=${arg%"$value"}
        value=${value#=}
        given=1
        ;;
      -?*) flag=$arg ;;
      *)
        [ -n "$endpoint" ] && write=1
        endpoint=$arg
        continue
        ;;
    esac
    case $flag in
      -i | --include | --paginate | --silent | --slurp | --verbose)
        [ -n "$given" ] && write=1
        continue
        ;;
      -X | --method | -f | --raw-field | -F | --field | -H | --header | -p | --preview | \
        -q | --jq | -t | --template | --cache | --hostname | --input) ;;
      *)
        write=1
        continue
        ;;
    esac
    if [ -z "$given" ]; then
      if [ $# -eq 0 ]; then
        write=1
        break
      fi
      value=$1
      shift
    fi
    case $flag in
      -X | --method) method=$value ;;
      --hostname) host=$value ;;
      --input) write=1 ;;
      -f | --raw-field | -F | --field)
        params=1
        case $flag:$value in
          *:query=*mutation* | -F:query=@* | --field:query=@*) write=1 ;;
          *:query=*) query=1 ;;
        esac
        ;;
    esac
  done
  [ -n "$write" ] && return 1
  # GraphQL はいつも POST なので、文の中身で見分ける。
  if [ "$endpoint" = graphql ]; then
    [ -n "$query" ]
    return
  fi
  case $method in
    GET | HEAD) return 0 ;;
    '') [ -z "$params" ] ;;
    *) return 1 ;;
  esac
}

# GitHub に書かないと分かっているコマンドか。ここにないものは、名義を確かめてから動かす。
reads() {
  [ $# -eq 0 ] && return 0
  # 使い方を見るだけの形。値を取る旗の値と取り違えないよう、位置を限る。
  case $#:${2-}:${3-} in
    1:*)
      case $1 in
        pr | issue | repo | run | workflow | release | label | cache | gist | project | secret | \
          variable | ruleset | config | alias | extension | auth | org | api) return 0 ;;
      esac
      ;;
    2:-h:* | 2:--help:*) return 0 ;;
    3:-*) ;;
    3:*:-h | 3:*:--help) return 0 ;;
  esac
  case $1 in
    -h | --help | --version | help | version | completion | status | browse | search) return 0 ;;
    api)
      shift
      api_reads "$@"
      return
      ;;
  esac
  case "$1 ${2-}" in
    'pr list' | 'pr ls' | 'pr view' | 'pr status' | 'pr checks' | 'pr diff' | 'pr checkout' | \
      'issue list' | 'issue ls' | 'issue view' | 'issue status' | \
      'repo list' | 'repo ls' | 'repo view' | 'repo clone' | \
      'run list' | 'run ls' | 'run view' | 'run watch' | 'run download' | \
      'workflow list' | 'workflow ls' | 'workflow view' | \
      'release list' | 'release ls' | 'release view' | 'release download' | \
      'label list' | 'label ls' | 'cache list' | 'cache ls' | \
      'gist list' | 'gist ls' | 'gist view' | 'gist clone' | \
      'project list' | 'project ls' | 'project view' | 'project field-list' | 'project item-list' | \
      'secret list' | 'secret ls' | 'variable list' | 'variable ls' | 'variable get' | \
      'ruleset list' | 'ruleset ls' | 'ruleset view' | 'ruleset check' | \
      'config list' | 'config ls' | 'config get' | 'alias list' | 'alias ls' | \
      'ssh-key list' | 'ssh-key ls' | 'gpg-key list' | 'gpg-key ls' | 'org list' | 'org ls' | 'attestation verify' | 'attestation download' | \
      'extension list' | 'extension ls' | 'extension search' | \
      'auth status' | 'auth token' | 'auth git-credential') return 0 ;;
  esac
  return 1
}

reads "$@" && exec "$real" "$@"

lower() {
  printf '%s' "$1" | LC_ALL=C tr '[:upper:]' '[:lower:]'
}

# 名義は途中で切り替わるので覚えず、書くたびに読む。標準入力は本物の gh のために残す。
actual=
if [ -n "$expected" ]; then
  actual=$(GH_FORCE_TTY='' GH_PAGER=cat "$real" api ${host:+--hostname "$host"} user --jq .login \
    </dev/null 2>/dev/null) || actual=
  # 変換できずに空どうしが同じに見えないよう、変えたあとの値で確かめる。
  now=$(lower "$actual") || now=
  if [ -n "$now" ] && [ "$now" = "$(lower "$expected")" ]; then
    exec "$real" "$@"
  fi
fi

# ここから先は止める。本物の gh はもう呼ばない。
# 記録に残すのはコマンドの種類とリポジトリだけで、本文や引数は残さない。
kind=other
origin=
case $1 in
  api)
    kind=api
    case $method in
      *[!A-Za-z]*) ;;
      *) kind="api ${method:-POST}" ;;
    esac
    ;;
  pr | issue | run | workflow | release | label | cache | secret | variable | ruleset | \
    repo | gist | project | auth | config | alias | extension)
    kind=$1
    case ${2-} in
      '' | *[!a-z-]*) ;;
      *) kind="$1 $2" ;;
    esac
    case $1 in
      repo | gist | project | auth | config | alias | extension) ;;
      *) origin=1 ;;
    esac
    ;;
esac

repo_of() {
  if [ "$1" = api ]; then
    for arg; do
      case $arg in
        repos/*/* | /repos/*/*)
          rest=${arg#/}
          rest=${rest#repos/}
          owner=${rest%%/*}
          rest=${rest#*/}
          printf '%s' "$owner/${rest%%[/?]*}"
          return
          ;;
      esac
    done
    return
  fi
  # 同じ旗でも、値を取らないコマンドがある（`pr merge -m` は --merge）。
  bare=
  case "$1 ${2-}" in
    'pr merge') bare=' -m ' ;;
    'pr review' | 'issue develop' | 'repo create') bare=' -c --comment ' ;;
  esac
  # `-d` は、ここだけ説明の文を取る。ほかでは --draft や --delete-branch。
  text=--desc
  case $1 in
    label | repo | gist | project) text=-d ;;
  esac
  url=
  while [ $# -gt 0 ]; do
    case $1 in
      # 空白や改行を含む語は文なので、中を見ない。
      *[[:space:]]*)
        shift
        continue
        ;;
    esac
    case $bare in
      *" $1 "*)
        shift
        continue
        ;;
    esac
    case $1 in
      # 文を取る旗の値は読み飛ばす（本文の一部をリポジトリとして残さない）。
      -b | --body | -c | --comment | -t | --title | --subject | -F | --body-file | --notes-file | \
        -n | --notes | -m | --message | --description | --desc | "$text")
        [ $# -gt 1 ] && shift
        ;;
      -R | --repo)
        printf '%s' "${2-}"
        return
        ;;
      --repo=*)
        printf '%s' "${1#--repo=}"
        return
        ;;
      -R?*)
        printf '%s' "${1#-R}"
        return
        ;;
      https://*/*/*/pull/* | https://*/*/*/issues/*)
        # 前から owner と name を取る。名前が pull や issues のリポジトリもある。
        rest=${1#https://*/}
        owner=${rest%%/*}
        rest=${rest#*/}
        url=$owner/${rest%%/*}
        ;;
    esac
    shift
  done
  if [ -n "$url" ]; then
    printf '%s' "$url"
  elif [ -n "${GH_REPO-}" ]; then
    printf '%s' "$GH_REPO"
  elif [ -n "$origin" ]; then
    git config --get remote.origin.url 2>/dev/null
  fi
}

# URL に鍵が入っていることがあるので、最後の owner/name だけを残す。
repo=$(repo_of "$@")
case $repo in
  */*) ;;
  *) repo= ;;
esac
repo=${repo%/}
repo=${repo%.git}
name=${repo##*/}
owner=${repo%/*}
owner=${owner##*[/:]}
repo=$owner/$name
case $owner:$name in
  :* | *: | *[!A-Za-z0-9._:-]*) repo= ;;
esac

case $actual in
  *[!A-Za-z0-9_-]*) actual= ;;
esac
session=${CLAUDE_CODE_SESSION_ID-}
case $session in
  *[!A-Za-z0-9_-]*) session= ;;
esac
# 会話の ID が分からないか Deck の知らないものなら、Deck が作業フォルダで会話を探す。
cwd=$(pwd)
case $cwd in
  *'
'*) cwd= ;;
esac

# 同じ会話・同じ名義の食い違いは同じ名前になり、上書きで1件にまとまる。
key=$(printf '%s\n' "${session:-$cwd}" "$expected" "$actual" | cksum | tr ' ' -)
noted=
if [ -n "$key" ] && (
  umask 077
  printf '%s\n' "at=$(date +%s)" "session=$session" "cwd=$cwd" "expected=$expected" \
    "actual=$actual" "kind=$kind" "repo=$repo" >"$blocked/.$key.$$" &&
    mv -f "$blocked/.$key.$$" "$blocked/$key"
) 2>/dev/null; then
  noted=1
fi

{
  echo "Deck の関門が、gh の書き込みを止めました。GitHub には何も書いていません。"
  if [ -z "$expected" ]; then
    echo "この会話の企画は、GitHub の owner ごとに決めた名義が違い、どれで書くかを決められません。"
  elif [ -z "$actual" ]; then
    echo "決めた名義は $expected ですが、gh の今の名義を読めませんでした。"
  else
    echo "決めた名義は $expected ですが、gh の今の名義は $actual です。"
  fi
  echo "自分で名義を切り替えず（gh auth switch や gh auth login など）、ほかの方法でも書かずに、利用者に聞いてください。"
  if [ -n "$noted" ]; then
    echo "このことは Deck の判断待ちにも出ます。"
  else
    echo "Deck に記録を残せなかったので、このことを必ず利用者に伝えてください。"
  fi
} >&2
exit 1
