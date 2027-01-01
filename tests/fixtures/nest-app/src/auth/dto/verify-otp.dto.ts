import { PickType } from '@nestjs/swagger';
import { Length, IsNumberString } from 'class-validator';
import { RegisterDto } from './register.dto';

export class VerifyOtpDto extends PickType(RegisterDto, ['phoneNumber'] as const) {
  @IsNumberString()
  @Length(6, 6)
  otp: string;
}

export class ResendOtpDto extends PickType(RegisterDto, ['phoneNumber'] as const) {}

export class AuthTokensDto {
  accessToken: string;
  refreshToken: string;
  expiresIn: number;
}
