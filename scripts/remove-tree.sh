# Sourced by the scripts that delete a Package Store.

# Deletes a directory tree that may hold a Package Store. Store Entries are read-only, so this
# restores owner write permission first. `chmod -R` does not follow symlinks met during the walk,
# so nothing outside the tree changes. An Entry Check or another worker that outlived npm may add a
# file while `rm` runs. It ends once it sees the store go, so try again.
remove_tree() {
  local dir="$1" attempt
  for attempt in 1 2 3 4 5 6 7 8 9 10; do
    [ -e "$dir" ] || return 0
    chmod -R u+w "$dir" 2>/dev/null || true
    rm -rf "$dir" 2>/dev/null && return 0
    sleep 0.5
  done
  rm -rf "$dir"
}
