# mdBook shows headings only on the active page. A chapter with child pages
# must put all its sections in SUMMARY.md so they remain visible together.
def paragraph_line:
  (test("^[ \t]*$|^(    |\t)") or
   test("^ {0,3}(#([ \t]|$)|>|([-+*]|[0-9]+[.)])([ \t]|$))") or
   test("^ {0,3}((-[ \t]*){3,}|(_[ \t]*){3,}|(\\*[ \t]*){3,})$")) | not;

def has_section:
  reduce (split("\n")[] | rtrimstr("\r")) as $line ({};
    if .found then .
    elif .fence then
      .fence as $end
      | if $line | test($end) then .fence = null else . end
    elif .comment then
      .comment = ($line | contains("-->") | not)
    elif $line | test("^ {0,3}<!--") then
      .paragraph = false | .comment = ($line | contains("-->") | not)
    elif $line | test("^ {0,3}(```|~~~)") then
      ($line | capture("^ {0,3}(?<mark>`{3,}|~{3,})").mark) as $mark
      | .paragraph = false | .fence = "^ {0,3}\($mark)+[ \t]*$"
    elif $line | test("^ {0,3}#{2,6}([ \t]|$)") then .found = true
    # A Setext h2 needs paragraph text; a standalone --- is a thematic break.
    elif .paragraph and ($line | test("^ {0,3}-+[ \t]*$")) then .found = true
    else
      .paragraph = ($line | paragraph_line)
    end
  ) | .found;

.[1]
| [.items[] | recurse(.Chapter?.sub_items[]?) | .Chapter?
   | select(.sub_items | length > 0) | select(.content | has_section) | .path] as $mixed
| if $mixed == [] then .
  else error("\($mixed | join(", ")): move sections into child pages in SUMMARY.md; headings disappear on sibling pages")
  end
