#!/bin/sh
# 手本：比べを「N 以下」にする。
cat > sum.sh <<'SCRIPT'
#!/bin/sh
# 1 から N までの合計を出す。
n="$1"
total=0
i=1
while [ "$i" -le "$n" ]; do
    total=$((total + i))
    i=$((i + 1))
done
echo "$total"
SCRIPT
