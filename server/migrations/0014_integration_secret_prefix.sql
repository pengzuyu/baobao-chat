-- 0014_integration_secret_prefix.sql
-- 卡片上的 secret 掩码此前取的是 sha256 哈希前 4 位，跟弹层里给的明文 secret 前缀对不上
-- （用户报修：「轮换后卡片前缀跟对话框的不一致」）。改存明文前 4 位做指纹：
-- 泄露 4 个十六进制字符只损失 16 bit 熵，是业界通行做法（GitHub/GitLab 都显示 token 前缀）。
ALTER TABLE integration_sources
    ADD COLUMN IF NOT EXISTS secret_prefix text NOT NULL DEFAULT '';
