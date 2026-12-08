# mock-llm

녹화와 원본 대조에 쓰는 가짜 LLM 서버다(ADR-020). 의존성 없이 Node 24로 실행한다.

```sh
node tools/mock-llm/server.mjs
```

위 진입점은 Pi 녹화와 원본 대조에 쓴다. Pixy 실행을 대조하는 실행기는 `node tools/mock-llm/pixy-server.mjs`로 별도 서버를 시작한다.

- 주소: `http://127.0.0.1:47431`. `MOCK_LLM_PORT`로 바꾼다.
- 시나리오: `tools/mock-llm/scenarios/<이름>.json`. `MOCK_LLM_SCENARIOS`로 폴더를 바꾼다.
- 요청 기록: `MOCK_LLM_LOG_DIR`를 주면 정규화한 요청을 `<시나리오>-<형식>-<단계>-<요약값>.json`으로 쓴다.

## 사례 설정

`models.json`의 provider `baseUrl`을 `http://127.0.0.1:47431/s/<시나리오>`로 둔다. 시나리오 요청은 `POST`만 받으며 쿼리를 제외한 경로와 인증 헤더를 검사한다.

| `api` | `baseUrl` 뒤에 붙는 경로 | 인증 헤더 |
|---|---|---|
| `openai-completions` | `/chat/completions` | `authorization: Bearer test-key` |
| `openai-responses` | `/responses` | `authorization: Bearer test-key` |
| `anthropic-messages` | `/v1/messages` | `x-api-key: test-key` |
| `openai-codex-responses` | `/codex/responses` | `chatgpt-account-id: acct_mock`과 비어 있지 않은 Bearer 토큰 |

메서드나 인증 헤더가 맞지 않으면 원인과 함께 HTTP 400을 반환한다. Codex는 Responses와 같은 SSE 형식을 쓴다. Pi에서 Codex를 호출할 때는 `https://api.openai.com/auth`의 `chatgpt_account_id` 클레임이 `acct_mock`인 JWT를 API 키 자리에 넣고, `settings.json`에 `"transport": "sse"`를 둔다.

녹화할 때는 `HOME`을 사례 폴더로 격리한다. 원본은 `~/.agents/skills` 같은 사용자 폴더를 읽어 시스템 프롬프트에 넣는다.

## 시나리오 형식

```json
{
  "turns": [
    { "toolCalls": [{ "name": "bash", "arguments": { "command": "echo hi" } }], "usage": { "input": 150, "output": 12 } },
    { "text": "done. digest={{digest}}" }
  ]
}
```

- `turns`를 앞에서부터 확인해 처음 일치하는 턴을 보낸다. `when`이 없으면 앞선 assistant 응답 수가 해당 턴의 0부터 시작하는 순번과 같을 때 일치한다. 일치하는 턴이 없으면 HTTP 400을 반환한다.
- `when`에 적은 조건은 모두 일치해야 한다. 정수 `assistantCount`와 `userCount`는 이전 assistant 응답 수와 요청의 user 메시지 수를 지정한다. 문자열 `lastUserIncludes`와 `systemIncludes`는 마지막 user 메시지와 시스템 지시문에 포함되어야 한다. `anyIncludes`는 압축 해제 직후의 정규화 전 요청 본문에 포함되어야 한다.
- `hold`를 지정하면 `POST /release/<시나리오>/<키>`가 올 때까지 응답을 기다리고, 30초 안에 오지 않으면 HTTP 500을 반환한다. release는 인증 없이 성공하며, 같은 키로 다시 요청해도 성공한다. 먼저 도착한 release는 이후 hold에도 적용된다. 선택적 `x-mock-llm-run` 헤더를 모델 요청과 release 양쪽에 같은 값으로 주면 실행별로 키를 격리할 수 있다. RPC 구동기는 release가 있는 사례마다 이 헤더를 설정한다.
- `delayMs`는 hold가 풀린 뒤 또는 hold가 없으면 즉시 시작하는 대기 시간이다. 대기 후 `error`가 있으면 `status`와 `body`를 HTTP 응답으로 보낸다. 문자열 본문은 그대로 보내고 나머지 값은 JSON으로 직렬화한다.
- `cutAfterEvents`를 0 이상의 정수로 지정하면 SSE 이벤트를 그 수까지 보낸 뒤 연결을 끊는다.
- `turn.text`와 `toolCalls[].arguments` 안의 문자열 값에 등장하는 `{{digest}}`를 정규화한 요청의 요약값으로 바꾼다.
- 사례가 Pixy 기본 프롬프트를 생성하게 되면 시나리오 최상위에 `"pixyDefaultPrompt": true`를 둔다. Pixy 서버는 각 턴에서 Anthropic의 `system`, Chat Completions의 `messages`, Responses·Codex의 `instructions` 또는 `input` 안의 시스템 입력을 확인한다. 생성된 프롬프트 한 곳의 preamble·규칙·문서 안내에서 이름 표의 Pixy 문구를 검증하고 Pi 문구로 되돌린 뒤 정규화한다. 이 설정은 제품 문구가 바뀌는 단위에서 적용한다.
- 정규화는 키를 정렬하고 요청 본문 최상위의 `prompt_cache_key`와 `metadata`를 뺀다. 시스템 프롬프트의 `<cwd>` 경로를 `<CWD>`로 바꾸고, `packages/coding-agent` 앞의 절대경로를 `<PKG>`로 바꾼다. 슬래시와 Windows 역슬래시 경로 모두 `<PKG>/packages/coding-agent/README.md` 같은 형태로 정규화한다.
- 스트리밍 요청만 받는다. 요청 본문의 zstd·gzip 압축을 푼다.

## RPC 녹화와 대조

```sh
tools/pixy/with-mock.sh tools/pixy/rpc/replay.sh record
tools/pixy/with-mock.sh tools/pixy/rpc/replay.sh check -- /path/to/pixy
```

`record`는 원본 번들로 사례를 두 번씩 실행하고, 두 기록이 모두 일치하면 `tests/pi-parity/rpc-cases`에 쓴다. `check`는 빌드의 기록을 저장본과 바이트 단위로 대조한다.

개별 사례는 `node tools/pixy/rpc/driver.mjs --scenario <파일> --out <파일> -- <실행 명령...>`으로 실행한다. `files` 경로는 임시 사례 폴더를 기준으로 하며 자식 프로세스는 그 안의 `work`에서 실행한다. `waitFor`는 이전 `waitFor`가 소비한 줄 이후에서 조건에 맞는 다음 줄을 찾는다. `match`와 `saveAs`에는 `data.messages.0.entryId`처럼 배열 인덱스를 포함한 점 경로를 쓴다. 전체 실행의 `timeoutMs`는 기본 60초이며 각 단계는 남은 시간 안에 끝나야 한다.
