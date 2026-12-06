# Issue tracker

Project work for this repository lives in **GitHub Issues on `Huijiro/mcp-docs`** (private). Use the `gh` CLI. Always pass `--repo Huijiro/mcp-docs` (or `-R`) so writes never land in another repo.

If `gh` fails with an auth error, stop and ask the user to restore access. Do not retry with another auth method.

## Routine operations

Use `--body-file <file>` (or a quoted heredoc) for multiline Markdown.

- Create: `gh issue create -R Huijiro/mcp-docs --title "..." --body-file <file> --label "..."`
- Read: `gh issue view <number> -R Huijiro/mcp-docs --comments`
- Search: `gh issue list -R Huijiro/mcp-docs --state open --json number,title,labels,assignees`
- Update body: `gh issue edit <number> -R Huijiro/mcp-docs --body-file <file>`
- Comment: `gh issue comment <number> -R Huijiro/mcp-docs --body-file <file>`
- Label: `gh issue edit <number> -R Huijiro/mcp-docs --add-label "..."` / `--remove-label "..."`
- Claim: `gh issue edit <number> -R Huijiro/mcp-docs --add-assignee @me`
- Close: post the resolution comment first, then `gh issue close <number> -R Huijiro/mcp-docs`

## Wayfinding operations

Native sub-issues and issue dependencies are available. Verified via GraphQL introspection on 2026-12-05: `Issue.subIssues`, `Issue.blockedBy`, mutations `addSubIssue(issueId, subIssueId)` and `addBlockedBy(issueId, blockingIssueId)`.

GraphQL mutations take node IDs, not numbers. Get one with:

```sh
gh issue view <number> -R Huijiro/mcp-docs --json id --jq .id
```

- **Map:** one issue labelled `wayfinder:map`. Find it with `gh issue list -R Huijiro/mcp-docs --label wayfinder:map --state all`.
- **Child ticket:** a native sub-issue of the map, labelled `wayfinder:<type>` (`research`, `prototype`, `grilling`, `task`). Attach after creating:

  ```sh
  gh api graphql -f query='mutation($p:ID!,$c:ID!){ addSubIssue(input:{issueId:$p, subIssueId:$c}){ issue{ number } } }' -f p=<MAP_NODE_ID> -f c=<CHILD_NODE_ID>
  ```

- **Blocking:** native dependency. "`<blocked>` is blocked by `<blocker>`":

  ```sh
  gh api graphql -f query='mutation($i:ID!,$b:ID!){ addBlockedBy(input:{issueId:$i, blockingIssueId:$b}){ issue{ number } } }' -f i=<BLOCKED_NODE_ID> -f b=<BLOCKER_NODE_ID>
  ```

  Wire blocking in a second pass, after every ticket exists.

- **Frontier:** open sub-issues of the map with no assignee and no open blockers, in sub-issue order:

  ```sh
  gh api graphql -f query='query($n:Int!){ repository(owner:"Huijiro",name:"mcp-docs"){ issue(number:$n){ subIssues(first:100){ nodes{ number title state assignees(first:1){totalCount} blockedBy(first:20){ nodes{ state } } } } } } }' -F n=<MAP_NUMBER> \
    --jq '.data.repository.issue.subIssues.nodes[] | select(.state=="OPEN" and .assignees.totalCount==0 and ([.blockedBy.nodes[] | select(.state=="OPEN")] | length)==0) | "#\(.number) \(.title)"'
  ```

- **Claim:** assign the ticket to `@me` before doing any work.
- **Resolve:** post the answer as a resolution comment, close the ticket, then edit the map body to append `- [<ticket title>](<url>): <one-line gist>` under `## Decisions so far`.
- **Out of scope:** close the ticket as "not planned" (`gh issue close <n> --reason "not planned"`) and add one line under the map's `## Out of scope`.

## Labels

Wayfinder uses `wayfinder:map`, `wayfinder:research`, `wayfinder:prototype`, `wayfinder:grilling`, `wayfinder:task`.
