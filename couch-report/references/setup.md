# couch-report 설치

`<pkg>` 는 이 스킬 폴더(`couch-report/`)다. `S` = `node <pkg>/scripts/cli.mjs`.

## 1. 의존성

1. `npm --prefix <pkg> ci` — package-lock.json 에 고정된 버전만 설치한다.
2. `node <pkg>/node_modules/playwright-core/cli.js install chromium-headless-shell` — 렌더 검사용 브라우저(약 100MB)를 Playwright 캐시에 한 번 내려받는다. 버전은 playwright-core 에 고정되어 있다.
3. `S doctor` — 항목마다 `ok` 또는 `missing` 한 줄과 고치는 명령을 출력한다. 필수 항목이 빠지면 exit 2.

브라우저나 폰트가 없으면 `check`·`export` 의 렌더 검사는 `INCOMPLETE` 이고 통과로 치지 않는다.

## 2. 스킬 연결

전역 스킬로만 쓴다. 사용자 허락을 받은 뒤 `ln -s <pkg> ~/.claude/skills/couch-report`. install 명령은 링크를 만들지 않는다.

## 3. 훅 (선택, 사용자 허락 필요)

`S install --settings ~/.claude/settings.json --home ~/.claude/couch-report`

- PreToolUse(`publish_files`·`publish_version`·`edit_version`·`SendUserFile`), PostToolUse, Stop 에 couch-report 항목을 하나씩 더한다. 다른 키와 훅은 그대로 두고, 다시 실행해도 바뀌지 않는다.
- `S uninstall --settings <path>` 는 couch-report 훅 항목만 지운다.
- 작업 폴더 등록부는 `COUCH_REPORT_HOME`(기본 `~/.claude/couch-report`)에 있다.

훅이 하는 일:

- 등록된 작업 폴더 안의 파일이나 couch-report 생성기 메타가 든 내용은 유효하게 export 된 파일과 같을 때만 전달을 허락한다.
- 작업 폴더 밖 경로와 메타 없는 내용은 그대로 통과한다(couch-review 게시 포함).
- couch-report 로 게시한 artifact 를 `edit_version` 으로 고치는 것은 막는다.
- 응답이 끝날 때 export 되지 않은 실패·변경 상태가 있으면 Stop 을 막는다(같은 상태에 최대 2번).

## 4. 지원하는 전달 경로

- 훅이 없으면 지원하는 전달 경로는 `out/` 에 export 된 파일을 그대로 보내는 것뿐이다. 이때 전달 단계의 검사는 강제되지 않는다.
- 훅이 있으면 위 도구로 보내는 export 파일만 검사된다. 그 밖의 게시 경로는 강제하지 않는다.
- 검사기 코드를 고칠 수 있는 사람은 검사를 우회할 수 있다.

## 5. 남는 위험

훅은 등록 타임아웃보다 짧은 내부 기한을 두고, 오류나 기한 초과 때 막는 응답을 낸다. 응답 JSON 은 4 KiB 이하로 한 번에 쓴다. 그래도 Claude Code 가 등록 타임아웃에 훅을 강제 종료하는 경우의 결과는 훅이 통제하지 못한다.
