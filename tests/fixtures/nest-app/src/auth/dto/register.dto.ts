import { ApiProperty, ApiPropertyOptional } from '@nestjs/swagger';
import { IsBoolean, IsEmail, IsEnum, IsOptional, IsPhoneNumber, IsString, Matches, MaxLength, MinLength } from 'class-validator';

export enum Country {
  Nigeria = 'NG',
  Kenya = 'KE',
  Ghana = 'GH',
}

export class RegisterDto {
  @ApiProperty({ example: '+2348012345678' })
  @IsPhoneNumber()
  phoneNumber: string;

  @IsEmail()
  email: string;

  @IsString()
  @MinLength(2)
  @MaxLength(50)
  firstName: string;

  @IsString()
  @MinLength(2)
  lastName: string;

  /* Must contain upper, lower and a digit. */
  @Matches(/^(?=.*[a-z])(?=.*[A-Z])(?=.*\d).{10,}$/)
  password: string;

  @IsEnum(Country)
  country: Country;

  @IsBoolean()
  acceptTerms: boolean;

  @ApiPropertyOptional()
  @IsOptional()
  @IsString()
  referralCode?: string;
}
