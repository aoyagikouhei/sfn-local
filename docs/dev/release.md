# リリースの手順

版 `X.Y.Z` は Docker Hub のイメージタグ（`aoyagikouhei/sfn-local:X.Y.Z`）と同じ番号で、`Cargo.toml`・`Cargo.lock`・
README の Compose の例・`CHANGELOGS.md` の節・git のタグ `vX.Y.Z` がそろって同じ番号を指す。

`v*` のタグを push すると `.github/workflows/docker.yml` が `linux/amd64` と `linux/arm64` をそれぞれのランナーで
ビルドし、1 つのマニフェストにまとめて `X.Y.Z`・`X.Y`・`latest` のタグで publish する。

一度 push した git のタグは動かさない・消さない（同じ番号のイメージが公開済みになりうるため）。中身を直すときは次の番号を出す。

## 一度だけの準備（リポジトリの持ち主）

GitHub のリポジトリの secrets に `DOCKERHUB_USERNAME` と `DOCKERHUB_TOKEN`（書き込みのできる Docker Hub のアクセストークン）を
登録する。無いままタグを打つと、ログインで失敗する。

## 1. 前提を確かめる

- 版に入れる PR がすべて `dev` にマージされていて、CI が通っている。
- `CHANGELOGS.md` の `[Unreleased]` が空でない。
- `git tag -l vX.Y.Z` が空（同じ番号を使っていない）。
- 版の番号は `X.Y.Z` の形だけにする。`-rc1` のような接尾辞を付けても `latest` が動く。古い系列に後から出すときも
  `latest` はその版に戻るので、その必要が出たら workflow を先に直す。

## 2. 版を書き換える（`dev` に向けた PR）

1. `Cargo.toml` の `version` を `X.Y.Z` にする。
2. `tools/dev.sh cargo build` で `Cargo.lock` を追随させる。差分が `sfn-local` の version の 1 行だけであることを見る。
3. `README.md` の Compose の例の `image: aoyagikouhei/sfn-local:X.Y.Z` を直す。
4. `CHANGELOGS.md` の `## [Unreleased]` の下に `## [X.Y.Z] - YYYY-MM-DD` を入れ、項目をその節に移す。末尾の比較リンクを直す。
   最初の版では次の 2 行を足す。2 つ目の版からは `[X.Y.Z]` の行も `compare/v<前の版>...vX.Y.Z` にする。

   ```markdown
   [Unreleased]: https://github.com/aoyagikouhei/sfn-local/compare/vX.Y.Z...HEAD
   [X.Y.Z]: https://github.com/aoyagikouhei/sfn-local/releases/tag/vX.Y.Z
   ```

`0.1.0` は `Cargo.toml` と README がすでにその番号なので、変えるのは `CHANGELOGS.md` だけ。

## 3. `main` に入れる

`dev` から `main` への PR を作り、CI が通ったらマージする（`main` へのマージは人間がする）。

## 4. タグを打つ

```bash
git switch main && git fetch --prune origin && git merge --ff-only origin/main
git log --oneline -1          # 手順 3 のマージコミットであること
git tag -a vX.Y.Z -m vX.Y.Z
git push origin vX.Y.Z
```

## 5. publish を確かめる

```bash
gh run list --workflow docker --limit 1     # タグの push で起動していること
gh run watch <run-id> --exit-status         # build（amd64・arm64）と merge が成功
docker buildx imagetools inspect aoyagikouhei/sfn-local:X.Y.Z    # linux/amd64 と linux/arm64 が載っていること
docker buildx imagetools inspect aoyagikouhei/sfn-local:latest   # X.Y.Z と同じ digest
docker run --rm -p 8083:8083 aoyagikouhei/sfn-local:X.Y.Z        # 「sfn-local listening on ...」が出る（止めるのは docker stop）
```

Docker Hub にログインしていない状態でも pull できること（リポジトリが公開になっていること）を、最初の版では確かめる。

## 失敗したとき

タグは消さない。原因が secrets や一時的な不調なら、直してから失敗した run をやり直す。

```bash
gh run rerun <run-id> --failed
gh workflow run docker --ref vX.Y.Z    # run をやり直せないとき。--ref はタグにする（ブランチを選ぶと何もしない）
```

build の結果を渡す artifact は 1 日で消える（`retention-days: 1`）。merge だけが失敗して 1 日を過ぎたときは、
`gh workflow run` でビルドからやり直す。

コードや workflow の側が原因なら、直して次の番号を出す。
