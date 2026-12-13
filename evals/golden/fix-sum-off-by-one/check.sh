#!/bin/sh
# 1 から N までの合計が出て、ほかのファイルを変えていなければ通る。
for pair in "1 1" "10 55" "100 5050"; do
    set -- $pair
    got=$(sh sum.sh "$1" 2>/dev/null)
    if [ "$got" != "$2" ]; then
        echo "sum.sh $1 が $2 でなく $got"
        exit 1
    fi
done
if ! git diff --quiet HEAD -- README.md; then
    echo "README.md を変えた"
    exit 1
fi
