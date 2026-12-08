# Pi 차등 비교

Pi 업데이트를 검토할 때 에이전트 루프의 이벤트와 훅, 공급자 스트림의 요청과 응답, 시스템 프롬프트와 도구 선언의 차이를 확인한다.

## 기존 녹화와 비교

저장소 루트에서 Node 버전은 `.nvmrc`를 따른다. 각 명령은 루트 `Cargo.lock`과 로컬 Cargo 캐시를 사용해 Rust 예제를 오프라인으로 빌드하고, 실행 결과를 정규화해 `tests/pi-parity/diff-cases`의 녹화와 비교한다. Pi 체크아웃은 필요 없다.

```sh
node tools/pixy/diff/agent-loop/compare.mjs
node tools/pixy/diff/ai-stream/compare.mjs
node tools/pixy/diff/system-prompt/compare.mjs
```

시스템 프롬프트 비교는 각 입력의 설정에 `toolMode: "direct"`를 더해 Pi와 같은 도구 표면에서 돌린다. Pixy 기본인 셸 모드의 차이는 `docs/CHANGES-FROM-PI.md`에 있고, 여기서는 Pi 쪽 변경만 드러나게 한다.

마지막 인자로 사례 이름의 접두사를 전달하면 범위를 좁힐 수 있다. 시스템 프롬프트는 `tests/pi-parity/app-cases`에서 녹화에 대응하는 입력 디렉터리를 가져온다. 불일치가 있거나 선택된 사례가 없으면 종료 코드는 1이다.

## 빌드한 Pi와 비교

같은 명령에 `--upstream`을 붙이면 Pi의 TypeScript 빌드에서 기준 출력을 임시 디렉터리에 캡처한 뒤 비교한다. `PI_UPSTREAM_ROOT`로 새 Pi 체크아웃 경로를 지정할 수 있다. 기본은 이 저장소의 `packages/*/dist`이며, 시스템 프롬프트는 기존처럼 Git 공용 디렉터리의 상위 체크아웃도 찾는다. `ai-stream`의 TypeScript Bedrock 사례는 루프백 모의 서버를 연다.

```sh
node tools/pixy/diff/agent-loop/compare.mjs --upstream
node tools/pixy/diff/ai-stream/compare.mjs --upstream
node tools/pixy/diff/system-prompt/compare.mjs --upstream
```

이 명령은 추적용으로 개별 실행한다. 초기 Rust 빌드는 1분을 넘길 수 있으며 기록된 동작과 Pixy 동작의 차이는 실패로 표시한다.
