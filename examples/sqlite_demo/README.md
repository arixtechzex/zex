# sqlite_demo

Dùng SQLite từ Zex: tạo bảng, thêm và đọc lại, trong một cơ sở dữ liệu ở bộ nhớ.

| Tệp | Là gì |
|---|---|
| `src/sqlite3.zex` | do `zex bindgen` sinh ra từ `sqlite3.h` của SDK macOS; không sửa tay |
| `src/db.zex` | lớp vỏ an toàn viết tay: mọi `unsafe` của chương trình nằm ở đây |
| `src/main.zex` | chương trình, không có `unsafe` |

Chạy: `zex run` trong thư mục này. Kết quả phải đúng như `expected.out`.

## Sinh lại `sqlite3.zex`

Tệp sinh ra là cho đúng máy đã sinh nó. Ở máy khác, và khi SQLite đổi phiên bản, sinh
lại trước khi build. `zex bindgen` chỉ đọc tiêu đề và nhờ trình biên dịch C đối chiếu;
không chạy gì của thư viện.

macOS:

```sh
(cd "$(xcrun --show-sdk-path)/usr/include" && zex bindgen --link sqlite3 sqlite3.h) > sqlite3.zex
mv sqlite3.zex src/
```

Linux (Debian, Ubuntu: cần gói `libsqlite3-dev`):

```sh
zex bindgen --link sqlite3 /usr/include/sqlite3.h > sqlite3.zex
mv sqlite3.zex src/
```

## Con trỏ hàm rỗng

C nhận `NULL` ở chỗ của một hàm gọi lại. Tệp sinh ra có sẵn `null_fn()` cho việc đó:

```zex
sqlite3.sqlite3_exec(db, sql, sqlite3.null_fn(), ptr.null(), ptr.null())
```

`SQLITE_STATIC` là `null_fn()`; `SQLITE_TRANSIENT` là địa chỉ -1, xem `set_text` trong
`src/db.zex`.
