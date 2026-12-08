#!/bin/sh
# Stands in for ssh: the machine is this one, its home is the folder of this
# script. The name of the machine says what it is like.
master= socket= files=
while :; do
  case $1 in
    -M) master=1; shift ;;
    -N | -tt) shift ;;
    -s) files=1; shift ;;
    -S) socket=$2; shift 2 ;;
    -O | -o | -p | -l | -i | -J) shift 2 ;;
    *) break ;;
  esac
done
host=$1
shift
HOME=$(dirname "$0")
SHELL=/bin/sh
export HOME SHELL
cd "$HOME" || exit 1
if [ -n "$master" ]; then
  echo "$host" >> connections
  case $host in
    down) echo 'no route' >&2; exit 255 ;;
    changed) echo '@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @' >&2; exit 255 ;;
    new)
      said=$("$SSH_ASKPASS" "The authenticity of host 'new' can't be established.
ED25519 key fingerprint is SHA256:abcdef.
Are you sure you want to continue connecting (yes/no/[fingerprint])? ") || said=no
      [ "$said" = yes ] || { echo 'Host key verification failed.' >&2; exit 255; } ;;
    asks)
      tries=0
      until [ "$("$SSH_ASKPASS" "me@asks's password: ")" = "$(cat password)" ]; do
        tries=$((tries + 1))
        [ $tries -lt 3 ] || { echo 'me@asks: Permission denied (password).' >&2; exit 255; }
      done ;;
    never) exec sleep 1000 ;;
  esac
  : > "$socket"
  echo $$ > master
  exec sleep 1000
fi
if [ ! -e "$socket" ]; then echo 'no connection' >&2; exit 255; fi
if [ -n "$files" ]; then
  for server in $SFTP_SERVER /usr/lib/openssh/sftp-server /usr/libexec/sftp-server /usr/lib/ssh/sftp-server; do
    if [ -x $server ]; then exec $server; fi
  done
  exit 1
fi
case $host in
  files) echo 'This service allows sftp connections only.'; exit 1 ;;
  talks) echo Welcome; echo Welcome >&2 ;;
  cuts) if [ -p /dev/stdin ]; then head -c 100000 | sh -c "$1"; exit 255; fi ;;
esac
exec sh -c "$1"
