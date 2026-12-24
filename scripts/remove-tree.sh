# Sourced by the scripts that delete a Package Store.

# Deletes a directory tree that may hold a Package Store or files linked to one. Deleting a file
# needs write permission on its folder only, so this restores that for folders. Files keep their
# modes: they can be hardlinks to a store that stays. `find` does not follow symlinks, so nothing
# outside the tree changes. An Entry Check or another worker that outlived npm may add a file while
# `rm` runs. It ends once it sees the store go, so try again.
remove_tree() {
  local dir="$1" attempt
  for attempt in 1 2 3 4 5 6 7 8 9 10; do
    [ -e "$dir" ] || return 0
    find "$dir" -type d ! -perm -200 -exec chmod u+w {} + 2>/dev/null || true
    rm -rf "$dir" 2>/dev/null && return 0
    sleep 0.5
  done
  rm -rf "$dir"
}
